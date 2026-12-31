//! The one database of a vault, `bases.sqlite` in the directory kept for it, and how it comes to be there.
//!
//! It is never created by opening it, and a missing or damaged one is always reported, never replaced. Writers are
//! already serialised by the vault's write lock.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

use crate::connection::{connect, connect_as};
use crate::layout::lay_out;
use crate::replace::{set_aside_orphans, suffixed};
use crate::{HostFiles, PlacesFiles, RecordsError, patience};

/// The database's file name. Everything this crate puts beside it begins with it.
pub(crate) const NAME: &str = "bases.sqlite";

/// Returns where the database is kept under `directory`, whether or not it exists.
#[must_use]
pub fn database_file(directory: &Path) -> PathBuf {
    directory.join(NAME)
}

/// Whether a database is opened to be changed or only to be looked at.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Access {
    /// Read and write, playing back whatever a process that died left unfinished.
    #[default]
    Change,
    /// Read only, leaving every byte of the database and beside it as it was.
    Look,
}

/// What a connection last saw of the changes made by others. Two taken from one connection are equal unless another
/// connection has committed a change between them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DataVersion(i64);

/// An open vault database.
#[derive(Debug)]
pub struct VaultDatabase {
    pub(crate) connection: Connection,
    file: PathBuf,
}

impl VaultDatabase {
    /// Opens the database, changing nothing in its layout.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::Missing`] when there is none, [`RecordsError::Damaged`], [`RecordsError::Busy`], or
    /// [`RecordsError::Incompatible`] when the file cannot be used, and [`RecordsError::Interrupted`] for a connection
    /// that only looks at a database whose journal is still to be played back.
    pub fn open(directory: &Path, access: Access) -> Result<Self, RecordsError> {
        Self::open_file(database_file(directory), access)
    }

    /// Opens the database, first making an empty one where there is none. The caller holds the vault's write lock, and
    /// has settled that no base's records are lost by the database being absent.
    ///
    /// # Errors
    ///
    /// As [`Self::open`] for a database that is there, which is never replaced, and the failure to make one.
    pub fn open_or_create(directory: &Path) -> Result<Self, RecordsError> {
        Self::open_or_create_with(directory, &HostFiles)
    }

    fn open_or_create_with(directory: &Path, files: &dyn PlacesFiles) -> Result<Self, RecordsError> {
        let file = database_file(directory);
        if file.try_exists().map_err(|source| RecordsError::Folder { source })? {
            // One made a moment ago may not have had its name flushed, which a sidecar is about to depend on.
            files
                .settle(directory)
                .map_err(|source| RecordsError::Place { source })?;
        } else {
            // A journal left without its database would be played back into the new one.
            set_aside_orphans(files, &file)?;
            build(&file, files)?;
        }
        Self::open_file(file, Access::Change)
    }

    pub(crate) fn open_file(file: PathBuf, access: Access) -> Result<Self, RecordsError> {
        if !file.try_exists().map_err(|source| RecordsError::Folder { source })? {
            return Err(RecordsError::Missing);
        }
        let connection = connect_as(access, &file)?;
        Ok(Self { connection, file })
    }

    /// Closes the database, reporting a failure to do so.
    pub(crate) fn close(self) -> Result<(), RecordsError> {
        self.connection
            .close()
            .map_err(|(_, source)| RecordsError::from(source))
    }

    /// Runs `operation`, waiting for a locked database only if it was not found locked a moment ago. `is_busy` tells
    /// the failure of one that still is.
    ///
    /// # Errors
    ///
    /// Returns the operation's failure.
    pub fn patiently<T, E>(
        &mut self,
        operation: impl FnOnce(&mut Self) -> Result<T, E>,
        is_busy: impl FnOnce(&E) -> bool,
    ) -> Result<T, E> {
        // A wait that cannot be set leaves the one there was, which is only longer or shorter.
        let _ = self.connection.busy_timeout(patience::wait_for(&self.file));
        let result = operation(self);
        match &result {
            Ok(_) => patience::asked(&self.file, false),
            Err(error) if is_busy(error) => patience::asked(&self.file, true),
            Err(_) => {}
        }
        result
    }

    /// Returns what tells whether another connection, such as another process's, has changed the database.
    ///
    /// It is asked before an operation, so it waits for a locked database on the same terms as one, and a wait it has
    /// spent is not spent again.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn data_version(&self) -> Result<DataVersion, RecordsError> {
        // A wait that cannot be set leaves the one there was, which is only longer or shorter.
        let _ = self.connection.busy_timeout(patience::wait_for(&self.file));
        let version = self
            .connection
            .prepare_cached("PRAGMA data_version")
            .and_then(|mut statement| statement.query_row([], |row| row.get(0)));
        Ok(DataVersion(patience::heard(&self.file, version)?))
    }

    /// Starts a transaction that holds the write lock from the start, so that what it reads is what it writes over. The
    /// connection is not borrowed mutably, so it can be read while the transaction lasts; every caller holds
    /// `&mut self`.
    pub(crate) fn writing(&self) -> Result<Transaction<'_>, RecordsError> {
        writing(&self.connection)
    }
}

/// As [`VaultDatabase::writing`], for what holds only the connection.
pub(crate) fn writing(connection: &Connection) -> Result<Transaction<'_>, RecordsError> {
    Ok(Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?)
}

/// Builds an empty database beside its final name and renames it there, so that a crash never leaves a half-made one.
pub(crate) fn build(file: &Path, files: &dyn PlacesFiles) -> Result<(), RecordsError> {
    let Some(folder) = file.parent() else {
        return Err(RecordsError::Missing);
    };
    let new_folder = !folder.try_exists().map_err(|source| RecordsError::Folder { source })?;
    std::fs::create_dir_all(folder).map_err(|source| RecordsError::Folder { source })?;
    let unfinished = suffixed(file, ".new");
    for stale in [suffixed(&unfinished, "-journal"), unfinished.clone()] {
        match std::fs::remove_file(stale) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(RecordsError::Folder { source: error });
            }
            _ => {}
        }
    }
    let connection = connect(&unfinished, OpenFlags::SQLITE_OPEN_CREATE)?;
    lay_out(&connection)?;
    connection.close().map_err(|(_, source)| RecordsError::from(source))?;
    files
        .rename(&unfinished, file)
        .map_err(|source| RecordsError::Folder { source })?;
    // A sidecar goes on to name a base in this database, so its name, and that of a folder made for it, must outlast a
    // loss of power.
    files.settle(folder).map_err(|source| RecordsError::Place { source })?;
    if new_folder && let Some(above) = folder.parent() {
        files.settle(above).map_err(|source| RecordsError::Place { source })?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "database_test.rs"]
mod tests;
