//! Deleting a folder that holds records, with the store dealt with last.
//!
//! The folder is first renamed into a hidden temporary folder beside it, which shows that it can be taken away while
//! nothing has changed yet. Then the store removes the records, and only then are the files removed. A store that
//! refuses has the folder renamed back. Once the records are gone the deletion has happened, so what cannot be removed
//! is reported as a warning on a successful outcome and left for the operator.
//!
//! A process that stops between the rename and the store's removal leaves the records intact and the folder's files
//! under the temporary name; one that stops after it leaves only files there. The name starts with a dot, as the
//! temporary files of writes do, so neither the managed indexes nor the record scans take the files for notes.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use contextos_core::{DeleteMutation, OperationWarning, RecordStore, VaultPath};
use walkdir::WalkDir;

use crate::record_read::RecordFailure;
use crate::{Filesystem, FsError};

/// What a deleted folder leaves on disk when it cannot all be removed.
struct FolderLeft<'a> {
    deleted: &'a VaultPath,
    /// Vault-relative, with `/` separators.
    left: String,
}

impl From<FolderLeft<'_>> for OperationWarning {
    fn from(value: FolderLeft<'_>) -> Self {
        Self {
            code: "records/folder-left".to_owned(),
            message: format!(
                "the records below {} were deleted, but not all of {} could be removed from disk; remove by hand what is no longer wanted there",
                value.deleted.portable_relative(),
                value.left
            ),
        }
    }
}

/// A folder renamed out of the way, into a temporary folder made beside it.
struct SetAside {
    original: PathBuf,
    holder: PathBuf,
    moved: PathBuf,
}

impl SetAside {
    /// Renames the folder back where it was, returning whether it is there.
    fn put_back(&self) -> bool {
        // Something made at the path since is never renamed over.
        let back = matches!(self.original.try_exists(), Ok(false)) && fs::rename(&self.moved, &self.original).is_ok();
        if back {
            self.discard_holder();
        } else {
            tracing::warn!("a folder set aside for deletion could not be moved back");
        }
        back
    }

    /// The failure of a folder that stays where it was set aside, naming that place.
    fn left(&self, folder: &Path, cause: String) -> FsError {
        FsError::LeftMoved {
            path: folder.to_path_buf(),
            at: self.moved.clone(),
            cause,
        }
    }

    /// Removes the temporary folder, which stays while it still holds anything.
    fn discard_holder(&self) {
        let _ = fs::remove_dir(&self.holder);
    }

    /// The vault-relative path the folder has while set aside.
    fn relative(&self, path: &VaultPath) -> String {
        let parent = path.portable_relative();
        let parent = parent.rsplit_once('/').map_or("", |(parent, _)| parent);
        [
            Some(parent),
            self.holder.file_name().and_then(|name| name.to_str()),
            self.moved.file_name().and_then(|name| name.to_str()),
        ]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("/")
    }
}

impl Filesystem {
    /// Removes the records below the folder `request` names, and the folder with them, returning what was left.
    pub(crate) fn delete_record_folder(
        &self,
        store: &dyn RecordStore,
        request: &DeleteMutation,
        target: &Path,
    ) -> Result<Vec<OperationWarning>, FsError> {
        let path = &request.path;
        let failed = |error| FsError::from(RecordFailure { path, error });
        if !fs::symlink_metadata(target).is_ok_and(|metadata| metadata.is_dir()) {
            store.delete_folder(request).map_err(failed)?;
            return Ok(Vec::new());
        }
        require_removable(target)?;
        let records = self.records_below(path)?;
        let kept = self.kept_below(store, path, target)?;
        let mut aside = self.set_aside(path)?;
        // A store may tell its records by files that lie in this very folder, and must not lose sight of any.
        if let Some(moved) = &aside
            && !self.records_below(path).is_ok_and(|seen| {
                seen.files()
                    .map(|(below, _)| below)
                    .eq(records.files().map(|(below, _)| below))
            })
        {
            if !moved.put_back() {
                return Err(moved.left(target, "its records cannot be told with it set aside".to_owned()));
            }
            aside = None;
        }
        if let Err(error) = store.delete_folder(request) {
            if let Some(aside) = &aside
                && !aside.put_back()
            {
                return Err(aside.left(target, error.to_string()));
            }
            return Err(failed(error));
        }
        Ok(remove_set_aside(path, target, aside.as_ref(), &kept)
            .map(OperationWarning::from)
            .into_iter()
            .collect())
    }

    /// Renames the folder at `path` out of the way. The vault root has no folder beside it, so it stays where it is.
    fn set_aside(&self, path: &VaultPath) -> Result<Option<SetAside>, FsError> {
        if path.relative().as_os_str().is_empty() {
            return Ok(None);
        }
        let original = self.revalidate(path)?;
        let (Some(parent), Some(name)) = (original.parent(), original.file_name()) else {
            return Ok(None);
        };
        let failed = |source| FsError::DeletePath {
            path: original.clone(),
            source,
        };
        // Kept rather than dropped with its handle, which would remove whatever it then held.
        let holder = tempfile::Builder::new().tempdir_in(parent).map_err(failed)?.keep();
        let moved = holder.join(name);
        if let Err(source) = fs::rename(&original, &moved) {
            let _ = fs::remove_dir(&holder);
            return Err(failed(source));
        }
        Ok(Some(SetAside {
            original,
            holder,
            moved,
        }))
    }
}

/// Removes the folder's files after its records, leaving those in `kept` at their paths.
fn remove_set_aside<'a>(
    path: &'a VaultPath,
    folder: &Path,
    aside: Option<&SetAside>,
    kept: &HashSet<PathBuf>,
) -> Option<FolderLeft<'a>> {
    let left = |left| Some(FolderLeft { deleted: path, left });
    if let Some(aside) = aside {
        if kept.is_empty() {
            return match fs::remove_dir_all(&aside.moved) {
                Ok(()) => {
                    aside.discard_holder();
                    None
                }
                Err(_) => left(aside.relative(path)),
            };
        }
        // The files that stay are wanted at the paths they had.
        if !aside.put_back() {
            return left(aside.relative(path));
        }
    }
    remove_folder(folder, kept)
        .err()
        .and_then(|_| left(path.portable_relative()))
}

/// Checks, before anything is changed, that the folder and those in it are not read-only.
fn require_removable(folder: &Path) -> Result<(), FsError> {
    let directories = WalkDir::new(folder)
        .follow_links(false)
        .into_iter()
        .filter_map(|entry| match entry {
            Ok(entry) => entry.file_type().is_dir().then(|| Ok(entry.into_path())),
            Err(source) => Some(Err(FsError::WalkDirectory {
                path: folder.to_path_buf(),
                source,
            })),
        });
    // The folder's parent loses an entry too.
    for directory in folder
        .parent()
        .map(|parent| Ok(parent.to_path_buf()))
        .into_iter()
        .chain(directories)
    {
        let directory = directory?;
        let metadata = directory.metadata().map_err(|source| FsError::ReadMetadata {
            path: directory.clone(),
            source,
        })?;
        if metadata.permissions().readonly() {
            return Err(FsError::DeletePath {
                path: directory,
                source: std::io::ErrorKind::PermissionDenied.into(),
            });
        }
    }
    Ok(())
}

/// Removes the folder with everything below it but the files in `kept` and the folders that hold them.
fn remove_folder(folder: &Path, kept: &HashSet<PathBuf>) -> Result<(), FsError> {
    let failed = |source| FsError::DeletePath {
        path: folder.to_path_buf(),
        source,
    };
    if kept.is_empty() {
        return fs::remove_dir_all(folder).map_err(failed);
    }
    for entry in WalkDir::new(folder).follow_links(false).contents_first(true) {
        let entry = entry.map_err(|source| FsError::WalkDirectory {
            path: folder.to_path_buf(),
            source,
        })?;
        if entry.file_type().is_dir() {
            match fs::remove_dir(entry.path()) {
                Err(source) if source.kind() != std::io::ErrorKind::DirectoryNotEmpty => return Err(failed(source)),
                _ => {}
            }
        } else if !kept.contains(entry.path()) {
            fs::remove_file(entry.path()).map_err(failed)?;
        }
    }
    Ok(())
}
