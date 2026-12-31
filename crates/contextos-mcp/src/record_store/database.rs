//! The one open database of each vault. It is kept open, its statements with it, while the file is the one it opened,
//! and the file is inspected at every use, so that one removed or replaced is never read through an old handle.

use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use contextos_fs::FileVersion;
use contextos_records::{Access, DataVersion, RecordsError, VaultDatabase, database_file};

use super::error::RecordIssue;

/// Which state of which database was last looked at. Two are equal only when nothing but this process's own use has
/// touched the file between them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Seen {
    opened: u64,
    version: Option<DataVersion>,
}

#[derive(Debug)]
struct Open {
    file: FileVersion,
    identity: Identity,
    database: VaultDatabase,
}

#[derive(Debug, Default)]
struct Slot {
    open: Option<Open>,
    /// How many times a database has been opened here.
    opened: u64,
}

/// What tells one file from another put in its place.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Identity(u64, u64);

impl From<&Metadata> for Identity {
    fn from(metadata: &Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self(metadata.dev(), metadata.ino())
        }
        #[cfg(not(unix))]
        {
            let created = metadata
                .created()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .unwrap_or_default();
            Self(created.as_secs(), u64::from(created.subsec_nanos()))
        }
    }
}

/// The database of one vault.
#[derive(Debug)]
pub(super) struct Database {
    /// `None` when the default folder cannot be used.
    directory: Option<PathBuf>,
    slot: Mutex<Slot>,
}

/// Whether an operation failed only because the database was locked.
fn is_busy(issue: &RecordIssue) -> bool {
    issue.code() == "records/database-busy"
}

impl From<Option<PathBuf>> for Database {
    fn from(directory: Option<PathBuf>) -> Self {
        Self {
            directory,
            slot: Mutex::default(),
        }
    }
}

impl Database {
    /// The folder the database is kept in, or `None` when the vault has none that may be used.
    pub(super) fn directory(&self) -> Option<&Path> {
        self.directory.as_deref()
    }

    /// Runs `operation` on the vault's database, or on `None` when there is none. Nothing is created.
    ///
    /// # Errors
    ///
    /// Returns why the database cannot be used, or the operation's failure.
    pub(super) fn with<T>(
        &self,
        access: Access,
        operation: impl FnOnce(Option<(&mut VaultDatabase, Seen)>) -> Result<T, RecordIssue>,
    ) -> Result<T, RecordIssue> {
        let Some(directory) = self.directory.as_deref() else {
            return operation(None);
        };
        let file = database_file(directory);
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        let metadata = match std::fs::metadata(&file) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                slot.open = None;
                return operation(None);
            }
            Err(source) => return Err(RecordsError::Folder { source }.into()),
        };
        // A connection held open can write, and one opened only to look is not kept.
        if access == Access::Look {
            let mut database = VaultDatabase::open(directory, access)?;
            slot.opened = slot.opened.saturating_add(1);
            let seen = Seen {
                opened: slot.opened,
                version: None,
            };
            return database.patiently(|database| operation(Some((database, seen))), is_busy);
        }
        let version = FileVersion::from(&metadata);
        let mut open = match slot.open.take() {
            Some(open) if open.file == version => open,
            _ => {
                let database = VaultDatabase::open(directory, access)?;
                slot.opened = slot.opened.saturating_add(1);
                Open {
                    file: version,
                    identity: Identity::from(&metadata),
                    database,
                }
            }
        };
        let seen = Seen {
            opened: slot.opened,
            version: open.database.data_version().ok(),
        };
        let result = open
            .database
            .patiently(|database| operation(Some((database, seen))), is_busy);
        // The operation's own writes change the file, which is no reason to open it again.
        if let Ok(after) = std::fs::metadata(&file)
            && Identity::from(&after) == open.identity
        {
            open.file = FileVersion::from(&after);
            slot.open = Some(open);
        }
        result
    }

    /// Runs `operation`, which may put another file in the database's place, with the database not open here and not
    /// opened by another thread meanwhile. Windows replaces no file that is open. `operation` must not use this
    /// database through [`Self::with`].
    pub(super) fn released<T>(&self, operation: impl FnOnce() -> T) -> T {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        slot.open = None;
        operation()
    }

    /// Makes the database if there is none. The caller holds the vault's write lock and has settled that no base's
    /// records are lost by its being absent.
    ///
    /// # Errors
    ///
    /// Returns why it could not be made.
    pub(super) fn create(&self) -> Result<(), RecordIssue> {
        if let Some(directory) = self.directory.as_deref() {
            VaultDatabase::open_or_create(directory)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "database_test.rs"]
mod tests;
