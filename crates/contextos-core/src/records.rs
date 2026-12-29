//! The port for records that have a vault path but are held in a store rather than in a file.
//!
//! A record is addressed by the path it would have as a note, and reads as that note's text, so the filesystem
//! adapter can serve it to every tool that works on a path. Stores are handed only paths the adapter has already
//! confined to a vault root, and name records by vault-relative path with `/` separators.

use thiserror::Error;
use time::OffsetDateTime;

use crate::{
    ContentHash, DeleteMutation, DeleteOutcome, MoveMutation, MoveOutcome, VaultPath, VaultRootId, WriteMutation,
    WriteOutcome,
};

/// Which store a path belongs to. Two paths of one vault root with equal scopes are held by the same store, so a
/// record can move between them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordScope(String);

impl From<String> for RecordScope {
    fn from(value: String) -> Self {
        Self(value)
    }
}

/// What is known about one record without its text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordEntry {
    /// The vault-relative path, with `/` separators.
    pub path: String,
    /// The length in bytes of the record's note text.
    pub size: u64,
    pub created: OffsetDateTime,
    pub modified: OffsetDateTime,
    /// Changes with every write to the record.
    pub revision: i64,
    /// The hash of the record's note text.
    pub content_hash: ContentHash,
}

/// One record with its full note text, taken from a single state of the record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordText {
    pub entry: RecordEntry,
    pub content: String,
}

/// Where a store holds records that it cannot read at present, so that a reader keeping a copy of the vault leaves
/// what it holds there as it is rather than taking those records for deleted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UnreadableRecords {
    /// The records of the folder at this vault-relative path, and of the folders below it when included.
    Folder { path: String, includes_subfolders: bool },
    /// Records whose folder cannot be told.
    Anywhere,
}

impl UnreadableRecords {
    /// Whether an unread record could be at the vault-relative `path`: a `.md` file, not a folder's `index.md`, within
    /// these records' folder.
    #[must_use]
    pub fn may_hold(&self, path: &str) -> bool {
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
        let named_as_a_record = !name.eq_ignore_ascii_case("index.md")
            && std::path::Path::new(name)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"));
        named_as_a_record
            && match self {
                Self::Folder {
                    path: folder,
                    includes_subfolders,
                } => {
                    parent == folder
                        || (*includes_subfolders
                            && parent.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/')))
                }
                Self::Anywhere => true,
            }
    }
}

/// The records of one vault root as they can be told at present.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RecordListing {
    /// Every record that can be listed.
    pub records: Vec<RecordEntry>,
    /// Where there are records that cannot.
    pub unreadable: Vec<UnreadableRecords>,
}

/// Failures of a record store. No message may carry a record's content.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum RecordStoreError {
    #[error("no record at {path}")]
    NotFound { path: String },
    #[error("a record already exists at {path}")]
    AlreadyExists { path: String },
    #[error("the record at {path} changed since it was read")]
    Conflict {
        path: String,
        /// The hash of the record as it is now, or `None` when it is gone.
        current_hash: Option<ContentHash>,
    },
    /// Any other refusal or failure, under the store's own stable code.
    #[error("{message}")]
    Refused {
        code: &'static str,
        message: String,
        remediation: &'static str,
    },
}

/// What becomes of a file at a record's path when the record there is moved or deleted.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum NoteCustody {
    /// It shares the record's fate, moved or removed with it.
    #[default]
    Follows,
    /// It is a note the store wrote: it moves with its record, and the store removes it once the record is gone,
    /// having first kept anything written into it since.
    Generated,
    /// The store writes notes and did not write this one, so it is left where it is.
    Foreign,
}

/// A store of records addressed by vault path.
///
/// The caller serialises mutations per vault. Every mutation is atomic: it takes full effect or none.
pub trait RecordStore: std::fmt::Debug + Send + Sync {
    /// The scope `path` belongs to, whether or not a record exists there, or `None` when no store holds it.
    ///
    /// # Errors
    ///
    /// Returns the store's failure when it cannot tell.
    fn scope(&self, path: &VaultPath) -> Result<Option<RecordScope>, RecordStoreError>;

    /// The record at `path`, or `None` when there is none, which includes every path outside all scopes.
    ///
    /// # Errors
    ///
    /// Returns the store's failure when the record cannot be read.
    fn read(&self, path: &VaultPath) -> Result<Option<RecordText>, RecordStoreError>;

    /// What [`RecordStore::read`] reports about the record at `path`, for a store that can answer without
    /// producing the text.
    ///
    /// # Errors
    ///
    /// Returns the store's failure when the record cannot be read.
    fn entry(&self, path: &VaultPath) -> Result<Option<RecordEntry>, RecordStoreError> {
        Ok(self.read(path)?.map(|record| record.entry))
    }

    /// What becomes of a file on disk at `path` when the record there is moved or deleted.
    ///
    /// # Errors
    ///
    /// Returns the store's failure when it cannot tell, so that no file is touched.
    fn custody(&self, _path: &VaultPath) -> Result<NoteCustody, RecordStoreError> {
        Ok(NoteCustody::Follows)
    }

    /// Refuses to enumerate `folder` when it lies where a store holds records that it cannot serve, so that a base that
    /// cannot be read is never listed as though it were empty. Listing a folder above it is not refused.
    ///
    /// # Errors
    ///
    /// Returns why the records of the folder cannot be listed.
    fn check_folder(&self, _folder: &VaultPath) -> Result<(), RecordStoreError> {
        Ok(())
    }

    /// Every record of the vault root, in any order.
    ///
    /// # Errors
    ///
    /// Returns the store's failure when the records cannot be listed.
    fn list(&self, root: VaultRootId) -> Result<Vec<RecordEntry>, RecordStoreError>;

    /// What [`RecordStore::list`] lists, together with where records cannot be listed, for a reader that keeps a copy
    /// of the vault and so must tell a record that cannot be read from one that is gone.
    ///
    /// # Errors
    ///
    /// Returns the store's failure when nothing can be told.
    fn listing(&self, root: VaultRootId) -> Result<RecordListing, RecordStoreError> {
        Ok(RecordListing {
            records: self.list(root)?,
            unreadable: Vec::new(),
        })
    }

    /// As [`RecordStore::read`], for a reader that keeps a copy of the vault: where the store has not yet taken over a
    /// folder's files, it holds no record there rather than refusing.
    ///
    /// # Errors
    ///
    /// Returns the store's failure when a record it may hold cannot be read.
    fn read_held(&self, path: &VaultPath) -> Result<Option<RecordText>, RecordStoreError> {
        self.read(path)
    }

    /// Creates or replaces one record from its note text.
    ///
    /// `expected_hash` states what the caller observed: `None` requires that no record exists, and a hash requires
    /// the record to have it still. This holds whatever `force` says, which the caller has already applied. The
    /// outcome's `content_hash` is that of the text the next read returns, which may differ from the text given.
    ///
    /// # Errors
    ///
    /// Returns [`RecordStoreError::Conflict`] when the record is not as expected, or the store's refusal of the text.
    fn write(&self, request: &WriteMutation) -> Result<WriteOutcome, RecordStoreError>;

    /// Refuses a move that would part a store's own files from its records, and names the file that must move with
    /// the one asked for, as its source and destination. Nothing is changed.
    ///
    /// # Errors
    ///
    /// Returns why the move is refused.
    fn check_move(&self, _request: &MoveMutation) -> Result<Option<(VaultPath, VaultPath)>, RecordStoreError> {
        Ok(None)
    }

    /// Refuses a delete that would take away a file a store's records depend on. Nothing is changed.
    ///
    /// # Errors
    ///
    /// Returns why the delete is refused.
    fn check_delete(&self, _request: &DeleteMutation) -> Result<(), RecordStoreError> {
        Ok(())
    }

    /// Removes one record. The delete mode is the caller's concern: the store only removes.
    ///
    /// # Errors
    ///
    /// Returns [`RecordStoreError::NotFound`] when there is none.
    fn delete(&self, request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError>;

    /// Moves one record within its scope.
    ///
    /// # Errors
    ///
    /// Returns [`RecordStoreError::NotFound`] or [`RecordStoreError::AlreadyExists`], having changed nothing.
    fn move_record(&self, request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError>;

    /// Removes every record below the folder, all or none.
    ///
    /// # Errors
    ///
    /// Returns the store's failure, having removed nothing.
    fn delete_folder(&self, request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError>;

    /// Moves every record below the source folder to the same place below the destination, all or none.
    ///
    /// # Errors
    ///
    /// Returns the store's failure, having moved nothing.
    fn move_folder(&self, request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError>;
}

#[cfg(test)]
#[path = "records_test.rs"]
mod tests;
