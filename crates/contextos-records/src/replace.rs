//! Putting a newly built database in the place of one that is missing or damaged.
//!
//! The new database is built whole in a folder of the state directory that nothing else reads, and takes the place in
//! one rename. Nothing of what was there is removed: a damaged file keeps a second name before the rename covers its
//! first, and any journal beside the place is renamed aside, both because it is part of what was damaged and because
//! SQLite would otherwise play it back into the new database. Stopped at any step, the place holds what it held, or
//! nothing where it held nothing, or the whole new database.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use time::{OffsetDateTime, UtcOffset};

use crate::identity::database_file;
use crate::{DatabaseCondition, DatabaseId, DatabaseRole, RecordsError, inspect_database};

/// The folder under the state directory that a replacement is built in.
const STAGING: &str = "rebuild";
/// What SQLite may keep beside a database, by what it adds to the database's name.
const BESIDE: [&str; 3] = ["-journal", "-wal", "-shm"];

/// The file operations a replacement is made of, so that one stopped part-way can be tried.
pub trait PlacesFiles {
    /// Gives the file at `from` the further name `to`, which nothing has.
    ///
    /// # Errors
    ///
    /// Returns the failure, having changed nothing at `from`.
    fn keep(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Renames `from` to `to`, replacing in one step whatever is there.
    ///
    /// # Errors
    ///
    /// Returns the failure, having changed nothing.
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Makes the names in `directory` durable.
    ///
    /// # Errors
    ///
    /// Returns the failure.
    fn settle(&self, directory: &Path) -> io::Result<()>;
}

/// The host's own files.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostFiles;

impl PlacesFiles for HostFiles {
    fn keep(&self, from: &Path, to: &Path) -> io::Result<()> {
        match std::fs::hard_link(from, to) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
                // Not every filesystem gives a file two names, so it is copied where it cannot be linked. Closing a
                // descriptor of a database drops every lock this process holds on it, which here costs nothing: only a
                // damaged database is kept this way, the vault's write lock shuts out every writer, and no journal is
                // waiting to be played back, so nothing can write to the file while a reader has lost its lock.
                let mut source = File::open(from)?;
                let mut target = OpenOptions::new().write(true).create_new(true).open(to)?;
                io::copy(&mut source, &mut target)?;
                target.sync_all()
            }
            linked => linked,
        }
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    fn settle(&self, directory: &Path) -> io::Result<()> {
        // Only a Unix system lets a folder be opened and flushed.
        if cfg!(unix) {
            File::open(directory)?.sync_all()
        } else {
            Ok(())
        }
    }
}

/// One database to be put in the place of the lost database with the same id.
#[derive(Clone, Debug)]
pub struct Replacement {
    pub state_directory: PathBuf,
    pub id: DatabaseId,
    /// The base the database is for, as errors name it.
    pub base: String,
    /// When the replacement is made, which names what is set aside.
    pub at: OffsetDateTime,
}

impl Replacement {
    /// The state directory to build the new database under.
    #[must_use]
    pub fn staging(&self) -> PathBuf {
        self.state_directory.join(STAGING)
    }

    /// Removes what an earlier replacement, stopped before it took its place, left half built.
    ///
    /// # Errors
    ///
    /// Returns why it could not be removed.
    pub fn clear_staging(&self) -> Result<(), RecordsError> {
        let staged = database_file(&self.staging(), &self.id);
        let unfinished = staged.with_extension("new");
        for file in [
            suffixed(&staged, BESIDE[0]),
            suffixed(&unfinished, BESIDE[0]),
            unfinished,
            staged,
        ] {
            match std::fs::remove_file(file) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(self.failed(error)),
                _ => {}
            }
        }
        Ok(())
    }

    /// Puts the database built under [`Self::staging`] in the place of the live one, returning where everything that
    /// was there is now kept. The caller holds the vault's write lock and has closed the new database.
    ///
    /// # Errors
    ///
    /// Refuses unless the new database is a whole primary and the live one is missing or damaged, and returns the
    /// failure of a step. Either way the live place holds what it held, or still nothing.
    pub fn install(&self, files: &dyn PlacesFiles) -> Result<Vec<PathBuf>, RecordsError> {
        let base = || self.base.clone();
        match inspect_database(&self.staging(), &self.id) {
            DatabaseCondition::Sound(built) if built.role == DatabaseRole::Primary => {}
            _ => return Err(RecordsError::Incompatible { base: base() }),
        }
        let damaged = match inspect_database(&self.state_directory, &self.id) {
            DatabaseCondition::Missing => false,
            DatabaseCondition::Damaged => true,
            DatabaseCondition::Busy => return Err(RecordsError::Busy { base: base() }),
            _ => return Err(RecordsError::Exists { base: base() }),
        };
        let live = database_file(&self.state_directory, &self.id);
        let Some(folder) = live.parent() else {
            return Err(RecordsError::Missing { base: base() });
        };
        std::fs::create_dir_all(folder).map_err(|error| self.failed(error))?;
        let aside = self.unused_name(folder)?;
        let mut kept = Vec::new();
        if damaged {
            kept.push(aside.clone());
        }
        for suffix in BESIDE {
            let from = suffixed(&live, suffix);
            if from.try_exists().map_err(|error| self.failed(error))? {
                let to = suffixed(&aside, suffix);
                files.rename(&from, &to).map_err(|error| self.failed(error))?;
                kept.push(to);
            }
        }
        if damaged {
            files.keep(&live, &aside).map_err(|error| self.failed(error))?;
        }
        // What is set aside is on the disk under its new name before anything takes its old one.
        files.settle(folder).map_err(|error| self.failed(error))?;
        files
            .rename(&database_file(&self.staging(), &self.id), &live)
            .map_err(|error| self.failed(error))?;
        // The new database is in place whether or not the folder can be flushed, so a failure here is not one of the
        // replacement, which must not be reported as not having happened.
        let _ = files.settle(folder);
        Ok(kept)
    }

    /// A name to set the live database aside under, taken by neither a database nor anything beside one.
    fn unused_name(&self, folder: &Path) -> Result<PathBuf, RecordsError> {
        let at = self.at.to_offset(UtcOffset::UTC);
        let stamp = format!(
            "{}.damaged-{:04}{:02}{:02}T{:02}{:02}{:02}Z",
            self.id.as_ref(),
            at.year(),
            u8::from(at.month()),
            at.day(),
            at.hour(),
            at.minute(),
            at.second()
        );
        let mut count = 1_u32;
        loop {
            let nth = if count == 1 { String::new() } else { format!("-{count}") };
            let name = folder.join(format!("{stamp}{nth}.sqlite"));
            let mut taken = false;
            for suffix in std::iter::once("").chain(BESIDE) {
                taken |= suffixed(&name, suffix)
                    .try_exists()
                    .map_err(|error| self.failed(error))?;
            }
            if !taken {
                return Ok(name);
            }
            count = count.saturating_add(1);
        }
    }

    fn failed(&self, source: io::Error) -> RecordsError {
        RecordsError::Place {
            base: self.base.clone(),
            source,
        }
    }
}

fn suffixed(file: &Path, suffix: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
#[path = "replace_test.rs"]
mod tests;
