//! Comparing a path with what is sealed against it. Names are compared without regard to case, since a file system
//! that ignores it would otherwise open a sealed folder under another spelling.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::{PathError, VaultPath, VaultSet, resolve_with_missing_suffix};

/// The entries of one folder that is itself open, for a reader that asks of each whether it is sealed. One can be only
/// where the folder holds something sealed, which is settled once for all of them.
#[derive(Clone, Copy, Debug)]
pub struct EntriesIn<'a> {
    roots: &'a VaultSet,
    directory: &'a Path,
    may_seal: bool,
}

impl EntriesIn<'_> {
    /// Whether the entry `name` of the folder is sealed, as [`VaultSet::seals`] tells of its path.
    #[must_use]
    pub fn seals(&self, name: &str) -> bool {
        self.may_seal && self.roots.seals(&self.directory.join(name))
    }
}

/// The entries of `folder` whose names begin with `beginning`, and all that lies in them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SealedNames {
    pub folder: PathBuf,
    pub beginning: String,
}

impl VaultSet {
    /// This set with `folder` sealed: no path at or below it resolves, though the folders around it stay as they are.
    /// The folder need not exist yet, and one outside every root changes nothing.
    ///
    /// # Errors
    ///
    /// Returns why the folder cannot be resolved.
    pub fn sealing(mut self, folder: &Path) -> Result<Self, PathError> {
        self.sealed.push(resolve_with_missing_suffix(folder)?);
        Ok(self)
    }

    /// This set with every entry of `folder` whose name begins with `beginning` sealed, along with all that lies in
    /// one, whether or not any exists yet. The folder itself and its other entries stay open.
    ///
    /// # Errors
    ///
    /// Returns why the folder cannot be resolved.
    pub fn sealing_names(mut self, folder: &Path, beginning: &str) -> Result<Self, PathError> {
        self.sealed_names.push(SealedNames {
            folder: resolve_with_missing_suffix(folder)?,
            beginning: beginning.to_lowercase(),
        });
        Ok(self)
    }

    /// Whether the resolved path `path` is sealed or lies in what is.
    #[must_use]
    pub fn seals(&self, path: &Path) -> bool {
        self.sealed.iter().any(|folder| lies_within(path, folder))
            || self.sealed_names.iter().any(|names| {
                lies_within(path, &names.folder)
                    && path
                        .components()
                        .nth(names.folder.components().count())
                        .is_some_and(|name| begins_with(name.as_os_str(), &names.beginning))
            })
    }

    /// The entries of the open folder `directory`, to be asked about one by one.
    #[must_use]
    pub fn entries_in<'a>(&'a self, directory: &'a VaultPath) -> EntriesIn<'a> {
        let directory: &Path = directory.into();
        EntriesIn {
            roots: self,
            directory,
            may_seal: self.holds_sealed(directory),
        }
    }

    /// Whether the resolved path `path` is a folder that holds a sealed one, or is one, so that moving or removing it
    /// would take the sealed folder too.
    #[must_use]
    pub fn holds_sealed(&self, path: &Path) -> bool {
        self.sealed.iter().any(|folder| lies_within(folder, path))
            || self.sealed_names.iter().any(|names| lies_within(&names.folder, path))
    }

    /// The names sealed within a folder.
    #[must_use]
    pub fn sealed_names(&self) -> &[SealedNames] {
        &self.sealed_names
    }

    /// The sealed folders.
    #[must_use]
    pub fn sealed(&self) -> &[PathBuf] {
        &self.sealed
    }
}

/// Whether the resolved path `path` is `folder` or lies in it, comparing names without regard to case, so that two
/// spellings a file system would open as one folder are never taken for two.
#[must_use]
pub fn lies_within(path: &Path, folder: &Path) -> bool {
    #[cfg(test)]
    COMPARED.set(COMPARED.get() + 1);
    let mut names = path.components();
    folder.components().all(|wanted| {
        names
            .next()
            .is_some_and(|name| same_name(name.as_os_str(), wanted.as_os_str()))
    })
}

/// Whether `name` begins with `beginning`, which is already lowercase.
fn begins_with(name: &OsStr, beginning: &str) -> bool {
    if name.is_ascii() && beginning.is_ascii() {
        return name
            .as_encoded_bytes()
            .get(..beginning.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(beginning.as_bytes()));
    }
    lowered(name).starts_with(beginning)
}

/// Whether two names are the same once lowercased. Every path of every request is compared here, so the two cases
/// that bytes alone settle, identical names and names wholly in ASCII, allocate nothing. Any other pair is
/// lowercased in full, since a letter outside ASCII can lowercase to one inside it.
fn same_name(name: &OsStr, other: &OsStr) -> bool {
    if name == other {
        return true;
    }
    if name.is_ascii() && other.is_ascii() {
        return name.eq_ignore_ascii_case(other);
    }
    lowered(name) == lowered(other)
}

#[cfg(test)]
thread_local! {
    /// How many names this thread has lowercased, for tests of what comparing a path with the sealed ones costs.
    static LOWERED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many times this thread has compared a path with a folder, for the same.
    static COMPARED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn lowered(name: &OsStr) -> String {
    #[cfg(test)]
    LOWERED.set(LOWERED.get() + 1);
    name.to_string_lossy().to_lowercase()
}

#[cfg(test)]
#[path = "sealing_test.rs"]
mod tests;
