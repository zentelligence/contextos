//! The files of generated notes: looked at, written, and removed without following a link at their path.
//!
//! These are derived files. Writing one raises no operation event: the event of the change that made it is the one
//! that is indexed, logged, and versioned, so a note can never set off another round of that processing.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use contextos_core::{AppliesMutations, ContentHash, Origin, VaultPath, WriteContent, WriteMutation};
use walkdir::WalkDir;

use crate::discover::hash_file;
use crate::{Filesystem, FsError, read_regular_file};

/// What is at a note's path.
#[derive(Debug, Eq, PartialEq)]
pub enum NoteFile {
    Missing,
    /// A regular file, with its bytes.
    Holds(Vec<u8>),
    /// Something a note is never written over: a link, a folder, or a special file.
    Obstructed,
}

impl Filesystem {
    /// What is at `path` itself.
    ///
    /// # Errors
    ///
    /// Returns a typed failure when it cannot be looked at or read.
    pub fn inspect_note(&self, path: &VaultPath) -> Result<NoteFile, FsError> {
        let target: &Path = path.into();
        let metadata = match fs::symlink_metadata(target) {
            Ok(metadata) => metadata,
            Err(source) if source.kind() == ErrorKind::NotFound => return Ok(NoteFile::Missing),
            Err(source) if source.kind() == ErrorKind::NotADirectory => return Ok(NoteFile::Obstructed),
            Err(source) => {
                return Err(FsError::ReadMetadata {
                    path: target.to_path_buf(),
                    source,
                });
            }
        };
        if !metadata.is_file() {
            return Ok(NoteFile::Obstructed);
        }
        read_regular_file(target)
            .map(NoteFile::Holds)
            .map_err(|source| FsError::ReadContent {
                path: target.to_path_buf(),
                source,
            })
    }

    /// Writes a note atomically over the file that `replacing` is the hash of, or where there is none when it is
    /// `None`. A file saved there since it was looked at is not written over.
    ///
    /// # Errors
    ///
    /// Returns a typed conflict when something else is there now, or a confinement or persistence failure.
    pub fn write_note(&self, path: &VaultPath, content: &[u8], replacing: Option<&ContentHash>) -> Result<(), FsError> {
        // Bytes, so that the note holds exactly what was given.
        AppliesMutations::write(
            self,
            &WriteMutation {
                path: path.clone(),
                content: WriteContent::Binary(content.to_vec()),
                expected_hash: replacing.cloned(),
                force: false,
                origin: Origin::Internal("record-notes".to_owned()),
            },
        )
        .map(|_| ())
    }

    /// Removes the folders at and below `path` that hold nothing, as a folder deleted with the notes in it leaves
    /// once they are gone. A folder that holds anything stays, as does everything at a path that no longer passes
    /// vault validation.
    pub fn prune_empty_folders(&self, path: &VaultPath) {
        let Ok(folder) = self.revalidate(path) else {
            return;
        };
        if !fs::symlink_metadata(&folder).is_ok_and(|metadata| metadata.is_dir()) {
            return;
        }
        for entry in WalkDir::new(folder)
            .follow_links(false)
            .contents_first(true)
            .into_iter()
            .flatten()
        {
            if entry.file_type().is_dir() {
                // Refused for a folder that still holds something, which is the point.
                let _ = fs::remove_dir(entry.path());
            }
        }
    }

    /// Removes the file of a note that `holding` is the hash of; one already gone is left gone, and one saved since it
    /// was looked at is left as it is.
    ///
    /// # Errors
    ///
    /// Returns a typed conflict when something else is there now, or a confinement failure, or a failure when it
    /// cannot be removed.
    pub fn remove_note(&self, path: &VaultPath, holding: &ContentHash) -> Result<(), FsError> {
        let target = self.revalidate(path)?;
        let target = target.as_path();
        if self.inspect_note(path)? == NoteFile::Missing {
            return Ok(());
        }
        let current = hash_file(target)?;
        if current != *holding {
            return Err(FsError::Conflict {
                path: target.to_path_buf(),
                current_hash: Some(current),
            });
        }
        match fs::remove_file(target) {
            Err(source) if source.kind() != ErrorKind::NotFound => Err(FsError::DeletePath {
                path: target.to_path_buf(),
                source,
            }),
            _ => Ok(()),
        }
    }
}
