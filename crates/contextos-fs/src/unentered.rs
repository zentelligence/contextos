//! Folders this process may not enter. A walk of the vault fails at one, so that nothing takes what it holds for
//! gone. A reader that reports on the vault instead passes over it, and names it.

use std::io::ErrorKind;
use std::path::Path;

use contextos_core::VaultPath;

use crate::discover::{exclusion_matcher, forward_slash_display, is_excluded};
use crate::{Filesystem, FsError};

impl Filesystem {
    /// This adapter with its searches passing over a folder they may not enter, rather than failing at it, and not
    /// looking into hidden ones at all. It is for a reader that reports what it could not look at, as
    /// [`Self::unentered_folders`] tells, and never for one that takes a file it did not find to be gone.
    #[must_use]
    pub fn passing_over_unentered(mut self) -> Self {
        self.passes_over_unentered = true;
        self
    }

    /// Returns each folder below `path`, hidden ones aside, that cannot be listed or cannot be entered, by its path
    /// below it, in order. Nothing below such a folder is named, since none of it can be seen.
    ///
    /// # Errors
    ///
    /// Returns a typed error for an unauthorised path.
    pub fn unentered_folders(&self, path: &VaultPath) -> Result<Vec<String>, FsError> {
        let root = self.authorise(path)?;
        let excludes = exclusion_matcher(root, self.hidden(path)?, &[])?;
        let mut unentered = Vec::new();
        let mut folders = vec![root.to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
                // A link is not followed, as no walk follows one.
                if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    continue;
                }
                let found = entry.path();
                let relative = found.strip_prefix(root).map_err(|source| FsError::PrefixMismatch {
                    path: found.clone(),
                    source,
                })?;
                if is_excluded(&excludes, relative, true) {
                    continue;
                }
                if is_entered(&found) {
                    folders.push(found);
                } else {
                    unentered.push(forward_slash_display(relative));
                }
            }
        }
        unentered.sort();
        Ok(unentered)
    }
}

/// Whether what `folder` holds can be seen: it can be listed, and what it lists can be reached. A folder that has gone
/// holds nothing to see.
#[must_use]
pub fn is_entered(folder: &Path) -> bool {
    let gone = |error: std::io::Error| error.kind() == ErrorKind::NotFound;
    let listed = std::fs::read_dir(folder).map(drop);
    // Naming the folder's own entry takes the permission that reaching anything in it does.
    let reached = std::fs::metadata(folder.join(".")).map(drop);
    listed.and(reached).map_or_else(gone, |()| true)
}

#[cfg(all(test, unix))]
#[path = "unentered_test.rs"]
mod tests;
