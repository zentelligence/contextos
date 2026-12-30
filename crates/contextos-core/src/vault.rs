use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::{
    AppendMutation, AppendOutcome, ContentHash, DeleteMutation, DeleteOutcome, MoveMutation, MoveOutcome,
    PipelineResult, RestoreMutation, VaultPath, WriteMutation, WriteOutcome,
};

/// UTF-8 vault content plus its optimistic-concurrency identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VaultText {
    pub content: String,
    pub content_hash: ContentHash,
}

/// What was told of one folder at one moment, for one walk of the files directly in it. It is kept no longer than that
/// walk, so that a change made since is seen by the next.
///
/// The default says nothing, so that every file is read as a single read would read it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FolderWalk {
    plain: Option<VaultPath>,
}

impl FolderWalk {
    /// A walk of a folder in which there is nothing at the paths directly in it but the files themselves.
    #[must_use]
    pub const fn of_plain_files(folder: VaultPath) -> Self {
        Self { plain: Some(folder) }
    }

    /// Whether nothing but the files themselves is directly in the walked folder.
    #[must_use]
    pub const fn is_of_plain_files(&self) -> bool {
        self.plain.is_some()
    }

    /// Whether the file at `path` is read as it is on disk, with nothing else asked: only ever a file directly in the
    /// walked folder.
    #[must_use]
    pub fn reads_plainly(&self, path: &VaultPath) -> bool {
        self.plain.as_ref().is_some_and(|folder| {
            folder.root_id() == path.root_id() && path.relative().parent() == Some(folder.relative())
        })
    }
}

/// Filesystem kind exposed through the vault discovery port.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VaultEntryKind {
    File,
    Directory,
}

/// One direct child exposed through the vault discovery port.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VaultEntry {
    pub name: String,
    pub kind: VaultEntryKind,
}

/// Consumer-owned port for bounded optional UTF-8 reads.
pub trait ReadsVault: Send + Sync {
    type Error;

    /// Reads text, returning `None` only when the path does not exist.
    ///
    /// # Errors
    ///
    /// Returns the adapter's typed error for every failure other than absence.
    fn read_optional_text(&self, path: &VaultPath) -> Result<Option<VaultText>, Self::Error>;

    /// What to pass to [`ReadsVault::read_optional_text_in`] while reading the files directly in `folder`, for an
    /// adapter that would otherwise ask the same question at each of them.
    fn walk_folder(&self, _folder: &VaultPath) -> FolderWalk {
        FolderWalk::default()
    }

    /// As [`ReadsVault::read_optional_text`], for one file of a walk of its folder.
    ///
    /// # Errors
    ///
    /// As [`ReadsVault::read_optional_text`].
    fn read_optional_text_in(&self, _walk: &FolderWalk, path: &VaultPath) -> Result<Option<VaultText>, Self::Error> {
        self.read_optional_text(path)
    }
}

/// The direct children of a folder, with what was already read of those among them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FolderListing {
    pub entries: Vec<VaultEntry>,
    /// The frontmatter of the records among the entries, by file name. A file that is not among them is read by
    /// itself, which is also how any failure is told.
    pub fields: HashMap<String, Map<String, Value>>,
    /// Why records directly in the folder are not among the entries because they cannot be read, so that a reader
    /// keeping a copy of the folder leaves it as it is.
    pub unread: Option<crate::RecordStoreError>,
}

/// Consumer-owned port for direct-child discovery.
pub trait ListsVault: Send + Sync {
    type Error;

    /// Lists direct children in deterministic name order.
    ///
    /// # Errors
    ///
    /// Returns the adapter's typed discovery error.
    fn list(&self, path: &VaultPath) -> Result<Vec<VaultEntry>, Self::Error>;

    /// As [`ListsVault::list`], together with the fields of the records listed, for an adapter that holds records and
    /// can hand over both at once.
    ///
    /// # Errors
    ///
    /// As [`ListsVault::list`].
    fn list_with_fields(&self, path: &VaultPath) -> Result<FolderListing, Self::Error> {
        Ok(FolderListing {
            entries: self.list(path)?,
            fields: HashMap::new(),
            unread: None,
        })
    }
}

/// Consumer-owned port for append-only vault records.
pub trait AppendsVault: Send + Sync {
    type Error;

    /// Appends one complete record through the shared mutation pipeline.
    ///
    /// # Errors
    ///
    /// Returns the primary append error. Secondary failures remain in the
    /// successful result's warnings.
    fn append(&self, request: &AppendMutation) -> Result<PipelineResult<AppendOutcome>, Self::Error>;
}

/// Consumer-owned port for atomic vault renames.
pub trait MovesVault: Send + Sync {
    type Error;

    /// Moves one path through the shared mutation pipeline without replacing
    /// an existing destination.
    ///
    /// # Errors
    ///
    /// Returns the primary move error. Secondary failures remain in the
    /// successful result's warnings.
    fn move_path(&self, request: &MoveMutation) -> Result<PipelineResult<MoveOutcome>, Self::Error>;
}

/// Consumer-owned port for atomic, conflict-aware vault persistence.
pub trait WritesVault: Send + Sync {
    type Error;

    /// Persists one validated mutation through the shared write pipeline.
    ///
    /// # Errors
    ///
    /// Returns the primary persistence error. Secondary failures remain in the
    /// successful result's warnings.
    fn persist(&self, request: &WriteMutation) -> Result<PipelineResult<WriteOutcome>, Self::Error>;

    /// Materialises historical content as a new forward mutation.
    ///
    /// # Errors
    ///
    /// Returns the primary persistence error. Secondary failures remain in the
    /// successful result's warnings.
    fn restore(&self, request: &RestoreMutation) -> Result<PipelineResult<WriteOutcome>, Self::Error>;

    /// Deletes a validated file or empty directory through the shared pipeline.
    ///
    /// # Errors
    ///
    /// Returns the primary persistence error. Secondary failures remain in the
    /// successful result's warnings.
    fn delete(&self, request: &DeleteMutation) -> Result<PipelineResult<DeleteOutcome>, Self::Error>;
}
