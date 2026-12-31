//! Reading a record as the text file it stands for, and the facts about a path that only the store can tell.

use std::path::Path;

use contextos_core::{RecordEntry, RecordStoreError, RecordText, VaultPath};

use crate::{FileVersion, Filesystem, FsError};

/// A store's failure and the path the operation concerned, which names it as every other filesystem failure does.
pub(crate) struct RecordFailure<'a> {
    pub(crate) path: &'a VaultPath,
    pub(crate) error: RecordStoreError,
}

impl From<RecordFailure<'_>> for FsError {
    fn from(value: RecordFailure<'_>) -> Self {
        let absolute: &Path = value.path.into();
        let path = absolute.to_path_buf();
        match value.error {
            RecordStoreError::NotFound { .. } => Self::NotFound { path },
            RecordStoreError::AlreadyExists { .. } => Self::DestinationExists { path },
            RecordStoreError::Conflict { current_hash, .. } => Self::Conflict { path, current_hash },
            RecordStoreError::Refused {
                code,
                message,
                remediation,
            } => Self::Record {
                path,
                code,
                message,
                remediation,
            },
        }
    }
}

impl Filesystem {
    /// The record at `path`, which the caller has already authorised.
    pub(crate) fn record(&self, path: &VaultPath) -> Result<Option<RecordText>, FsError> {
        match &self.records {
            Some(store) => store
                .read(path)
                .map_err(|error| FsError::from(RecordFailure { path, error })),
            None => Ok(None),
        }
    }

    /// What is known about the record at `path` without its text.
    pub(crate) fn record_entry(&self, path: &VaultPath) -> Result<Option<RecordEntry>, FsError> {
        match &self.records {
            Some(store) => store
                .entry(path)
                .map_err(|error| FsError::from(RecordFailure { path, error })),
            None => Ok(None),
        }
    }

    /// The length in bytes of the record at `path`, or `None` when there is none, it cannot be told, or `path` is not
    /// one this adapter may read.
    #[must_use]
    pub fn record_size(&self, path: &VaultPath) -> Option<u64> {
        if !self.roots.authorises(path) {
            return None;
        }
        self.record_entry(path).ok().flatten().map(|record| record.size)
    }

    /// Whether `path` is a folder only because records lie below it, with nothing on disk there.
    pub(crate) fn is_record_folder(&self, path: &VaultPath) -> Result<bool, FsError> {
        let absolute: &Path = path.into();
        // The disk is asked first, since what is there needs nothing of the store.
        match &self.records {
            Some(store) if matches!(absolute.try_exists(), Ok(false)) => store
                .standing(path)
                .map(|standing| standing.below)
                .map_err(|error| FsError::from(RecordFailure { path, error })),
            _ => Ok(false),
        }
    }

    /// Why a file read found nothing at `path`: a folder of records is not a file, and anything else is missing.
    pub(crate) fn absent_file(&self, path: &VaultPath) -> FsError {
        let absolute: &Path = path.into();
        let path_buf = absolute.to_path_buf();
        match self.is_record_folder(path) {
            Ok(true) => FsError::NotFile { path: path_buf },
            Ok(false) => FsError::NotFound { path: path_buf },
            Err(error) => error,
        }
    }

    /// Refuses a record read in parts or lines when its version is no longer the one the caller expects, and
    /// otherwise returns it.
    pub(crate) fn record_version(
        path: &VaultPath,
        record: &RecordText,
        expected: Option<&FileVersion>,
    ) -> Result<FileVersion, FsError> {
        let version = FileVersion::from(&record.entry);
        match expected {
            Some(expected) if *expected != version => {
                let absolute: &Path = path.into();
                Err(FsError::VersionConflict {
                    path: absolute.to_path_buf(),
                    current_version: version,
                })
            }
            _ => Ok(version),
        }
    }
}
