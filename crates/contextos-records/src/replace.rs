//! Putting a newly built database in the place of one that is missing or damaged.
//!
//! Nothing of what was there is removed: a damaged file keeps a second name before the rename covers its first, and any
//! journal beside the place is renamed aside, both because it is part of what was damaged and because SQLite would
//! otherwise play it back into the new database. Stopped at any step, the place holds what it held, or nothing where it
//! held nothing, or the whole new database. Every name given here begins with the database's own, so what is set aside
//! is sealed as the database is.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use time::{OffsetDateTime, UtcOffset};

use crate::RecordsError;

/// What SQLite may keep beside a database, by what it adds to the database's name.
pub(crate) const BESIDE: [&str; 3] = ["-journal", "-wal", "-shm"];

/// The file operations that put a database in place, so that one stopped part-way can be tried.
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

/// Puts the database at `built` in the place of the one at `live`, which is missing or, when `damaged`, unreadable,
/// returning where everything that was there is now kept. The caller has settled which of the two it is.
pub(crate) fn take_place(
    files: &dyn PlacesFiles,
    built: &Path,
    live: &Path,
    damaged: bool,
    at: OffsetDateTime,
) -> Result<Vec<PathBuf>, RecordsError> {
    let Some(folder) = live.parent() else {
        return Err(RecordsError::Missing);
    };
    let at = at.to_offset(UtcOffset::UTC);
    let label = format!(
        "damaged-{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second()
    );
    let aside = unused_name(live, &label)?;
    let mut kept = Vec::new();
    if damaged {
        kept.push(aside.clone());
    }
    kept.extend(move_beside(files, live, &aside)?);
    if damaged {
        files
            .keep(live, &aside)
            .map_err(|source| RecordsError::Place { source })?;
    }
    // What is set aside is on the disk under its new name before anything takes its old one.
    files.settle(folder).map_err(|source| RecordsError::Place { source })?;
    files
        .rename(built, live)
        .map_err(|source| RecordsError::Place { source })?;
    // The new database is in place whether or not the folder can be flushed, so a failure here is not one of the
    // replacement, which must not be reported as not having happened.
    let _ = files.settle(folder);
    Ok(kept)
}

/// Sets aside what SQLite left beside a database that is not there, which it would play back into the next one.
pub(crate) fn set_aside_orphans(files: &dyn PlacesFiles, live: &Path) -> Result<(), RecordsError> {
    let aside = unused_name(live, "orphaned")?;
    let moved = move_beside(files, live, &aside)?;
    match live.parent() {
        Some(folder) if !moved.is_empty() => files.settle(folder).map_err(|source| RecordsError::Place { source }),
        _ => Ok(()),
    }
}

/// Renames whatever lies beside `live` to lie beside `aside`, returning the new names.
fn move_beside(files: &dyn PlacesFiles, live: &Path, aside: &Path) -> Result<Vec<PathBuf>, RecordsError> {
    let mut moved = Vec::new();
    for suffix in BESIDE {
        let from = suffixed(live, suffix);
        if from.try_exists().map_err(|source| RecordsError::Place { source })? {
            let to = suffixed(aside, suffix);
            files
                .rename(&from, &to)
                .map_err(|source| RecordsError::Place { source })?;
            moved.push(to);
        }
    }
    Ok(moved)
}

/// A name for setting `live` aside under, taken by neither a file nor anything beside one.
fn unused_name(live: &Path, label: &str) -> Result<PathBuf, RecordsError> {
    let mut count = 1_u32;
    loop {
        let nth = if count == 1 { String::new() } else { format!("-{count}") };
        let name = suffixed(live, &format!(".{label}{nth}"));
        let mut taken = false;
        for suffix in std::iter::once("").chain(BESIDE) {
            taken |= suffixed(&name, suffix)
                .try_exists()
                .map_err(|source| RecordsError::Place { source })?;
        }
        if !taken {
            return Ok(name);
        }
        count = count.saturating_add(1);
    }
}

pub(crate) fn suffixed(file: &Path, suffix: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
#[path = "replace_test.rs"]
mod tests;
