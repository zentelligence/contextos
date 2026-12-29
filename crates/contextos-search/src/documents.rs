//! The documents of one vault as search reads them: its files, and the records a store keeps at vault paths. A record
//! takes the place of a file at its path, and a record that cannot be read at present is never taken for one that is
//! gone.
//!
//! Every index enumerates, stats, and reads through [`Documents`]. A pass over many documents takes one
//! [`RecordSnapshot`] first, so it asks the store what it holds once rather than once per document. A vault with no
//! store pays nothing beyond the files themselves.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use contextos_core::{
    RecordEntry, RecordListing, RecordStore, RecordText, UnreadableRecords, VaultPath, VaultPathInput, VaultRootId,
    VaultSet,
};
use contextos_fs::HiddenPaths;
use time::OffsetDateTime;

use crate::SearchError;
use crate::service::scan::{is_excluded, is_markdown, walk_files, walk_markdown};

/// Where the records of every configured vault are read from.
#[derive(Clone, Debug)]
pub struct RecordSource {
    /// The store, which is asked only about paths confined to `roots`.
    pub store: Arc<dyn RecordStore>,
    /// The configured vaults, in the order the store knows them.
    pub roots: VaultSet,
}

/// The files and records of one vault root.
#[derive(Clone, Debug)]
pub(crate) struct Documents {
    root: PathBuf,
    records: Option<(RecordSource, VaultRootId)>,
}

impl From<PathBuf> for Documents {
    fn from(root: PathBuf) -> Self {
        Self { root, records: None }
    }
}

/// A document's state when it was read: if any part differs later, it has been written since.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SourceStamp {
    pub(crate) modified: SystemTime,
    pub(crate) len: u64,
    /// The record's revision; `None` for a file.
    revision: Option<i64>,
}

impl SourceStamp {
    /// The stamp of the regular file at `path`, or `None` when it is missing, not a regular file, or its metadata
    /// cannot be read.
    pub(crate) fn of(path: &Path) -> Option<Self> {
        let metadata = fs::metadata(path).ok().filter(std::fs::Metadata::is_file)?;
        Some(Self {
            modified: metadata.modified().ok()?,
            len: metadata.len(),
            revision: None,
        })
    }
}

impl From<&RecordEntry> for SourceStamp {
    fn from(entry: &RecordEntry) -> Self {
        Self {
            modified: SystemTime::from(entry.modified),
            len: entry.size,
            revision: Some(entry.revision),
        }
    }
}

/// One document's text with the stamp it had when read.
pub(crate) struct DocumentText {
    pub(crate) content: String,
    pub(crate) stamp: SourceStamp,
}

impl DocumentText {
    pub(crate) fn modified(&self) -> OffsetDateTime {
        OffsetDateTime::from(self.stamp.modified)
    }
}

impl From<RecordText> for DocumentText {
    fn from(value: RecordText) -> Self {
        Self {
            stamp: SourceStamp::from(&value.entry),
            content: value.content,
        }
    }
}

/// What the store holds of one vault root, as it could be told at one moment.
#[derive(Debug, Default)]
pub(crate) struct RecordSnapshot {
    records: BTreeMap<String, RecordEntry>,
    unreadable: Vec<UnreadableRecords>,
}

impl RecordSnapshot {
    /// The record at `relative`.
    pub(crate) fn record(&self, relative: &str) -> Option<&RecordEntry> {
        self.records.get(relative)
    }

    /// The path of every record.
    pub(crate) fn paths(&self) -> impl Iterator<Item = &str> {
        self.records.keys().map(String::as_str)
    }

    /// Where records cannot be listed.
    pub(crate) fn unreadable(&self) -> &[UnreadableRecords] {
        &self.unreadable
    }

    /// Whether what an index holds for `relative` must be kept although nothing can be read there now: an unread
    /// record may be at it.
    pub(crate) fn retains(&self, relative: &str) -> bool {
        !self.records.contains_key(relative) && self.unreadable.iter().any(|area| area.may_hold(relative))
    }

    /// Whether a file at `relative` must be left alone, because a record in a folder that cannot be read may take its
    /// place. Where not even the folder is known, files are read as files.
    pub(crate) fn withholds(&self, relative: &str) -> bool {
        !self.records.contains_key(relative)
            && self
                .unreadable
                .iter()
                .any(|area| matches!(area, UnreadableRecords::Folder { .. }) && area.may_hold(relative))
    }
}

impl Documents {
    /// The files below `root` with the records `source` holds for the vault root `root_id`.
    pub(crate) fn with_records(root: PathBuf, source: RecordSource, root_id: VaultRootId) -> Self {
        Self {
            root,
            records: Some((source, root_id)),
        }
    }

    /// What the store holds now. A store that cannot tell is reported as holding records anywhere, never as empty.
    pub(crate) fn snapshot(&self) -> RecordSnapshot {
        let Some((source, root_id)) = &self.records else {
            return RecordSnapshot::default();
        };
        match source.store.listing(*root_id) {
            Ok(RecordListing { records, unreadable }) => RecordSnapshot {
                records: records.into_iter().map(|entry| (entry.path.clone(), entry)).collect(),
                unreadable,
            },
            Err(error) => {
                tracing::warn!(error = %error, "the records of the vault could not be listed; the indexes keep them");
                RecordSnapshot {
                    records: BTreeMap::new(),
                    unreadable: vec![UnreadableRecords::Anywhere],
                }
            }
        }
    }

    /// The record at `relative`, or `None` when the store holds none there.
    ///
    /// # Errors
    ///
    /// Returns [`SearchError::Record`] when there may be one and it cannot be read.
    pub(crate) fn record(&self, relative: &str) -> Result<Option<DocumentText>, SearchError> {
        let Some((source, root_id)) = &self.records else {
            return Ok(None);
        };
        let Some(path) = vault_path(source, *root_id, relative) else {
            return Ok(None);
        };
        source
            .store
            .read_held(&path)
            .map(|held| held.map(DocumentText::from))
            .map_err(|source| SearchError::Record {
                path: relative.to_owned(),
                source,
            })
    }

    /// The record or regular file at `relative`, or `None` when there is neither.
    ///
    /// # Errors
    ///
    /// Returns [`SearchError::Record`] or [`SearchError::DocumentRead`] when it is there and cannot be read.
    pub(crate) fn read(&self, relative: &str) -> Result<Option<DocumentText>, SearchError> {
        match self.record(relative)? {
            Some(record) => Ok(Some(record)),
            None => self.file(relative),
        }
    }

    /// As [`Self::read`], asking the store only for a record `snapshot` lists.
    ///
    /// # Errors
    ///
    /// As [`Self::read`].
    pub(crate) fn read_listed(
        &self,
        snapshot: &RecordSnapshot,
        relative: &str,
    ) -> Result<Option<DocumentText>, SearchError> {
        if snapshot.record(relative).is_some() {
            self.read(relative)
        } else {
            self.file(relative)
        }
    }

    /// The stamp of the document at `relative`, without reading it.
    pub(crate) fn stamp(&self, snapshot: &RecordSnapshot, relative: &str) -> Option<SourceStamp> {
        match snapshot.record(relative) {
            Some(record) => Some(SourceStamp::from(record)),
            None => SourceStamp::of(&self.root.join(relative)),
        }
    }

    fn file(&self, relative: &str) -> Result<Option<DocumentText>, SearchError> {
        let absolute = self.root.join(relative);
        let failed = |source| SearchError::DocumentRead {
            path: relative.to_owned(),
            source,
        };
        // Taken before the read, so a write that lands during it leaves the stamp behind the content.
        let Some(stamp) = SourceStamp::of(&absolute) else {
            return Ok(None);
        };
        match contextos_fs::read_regular_text(&absolute) {
            Ok(content) => Ok(Some(DocumentText { content, stamp })),
            Err(source)
                if source.kind() == std::io::ErrorKind::NotFound || contextos_fs::is_not_regular_file(&source) =>
            {
                Ok(None)
            }
            Err(source) => Err(failed(source)),
        }
    }

    /// Every Markdown document outside the `excludes` prefixes, sorted: the records, and the files no unread record
    /// may take the place of.
    pub(crate) fn markdown(&self, snapshot: &RecordSnapshot, excludes: &[String]) -> Result<Vec<String>, SearchError> {
        self.markdown_below(snapshot, excludes, "")
    }

    /// [`Self::markdown`] of the folder `folder`, the whole vault when empty. A folder that is not on disk holds only
    /// records.
    pub(crate) fn markdown_below(
        &self,
        snapshot: &RecordSnapshot,
        excludes: &[String],
        folder: &str,
    ) -> Result<Vec<String>, SearchError> {
        let mut files = Vec::new();
        let directory = self.root.join(folder);
        if folder.is_empty() || directory.is_dir() {
            walk_markdown(&self.root, &directory, excludes, &mut files)?;
        }
        let mut found: BTreeSet<String> = files
            .into_iter()
            .map(|(relative, _)| relative)
            .filter(|relative| !snapshot.withholds(relative))
            .collect();
        found.extend(
            snapshot
                .paths()
                .filter(|path| is_below(path, folder) && is_markdown(path) && !is_excluded(excludes, path))
                .map(str::to_owned),
        );
        Ok(found.into_iter().collect())
    }

    /// Every file and record the vault does not hide, below `folder`: what links resolve against.
    pub(crate) fn files_below(
        &self,
        snapshot: &RecordSnapshot,
        hidden: &HiddenPaths,
        folder: &str,
    ) -> Result<BTreeSet<String>, SearchError> {
        let mut files = Vec::new();
        let directory = self.root.join(folder);
        if folder.is_empty() || directory.is_dir() {
            walk_files(&self.root, &directory, hidden, &mut files)?;
        }
        let mut found: BTreeSet<String> = files.into_iter().collect();
        found.extend(
            snapshot
                .paths()
                .filter(|path| is_below(path, folder) && !hidden.hides(path, false))
                .map(str::to_owned),
        );
        Ok(found)
    }

    /// The vault root on disk.
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }
}

/// Whether `path` lies below the folder `folder`, every path lying below the empty one.
fn is_below(path: &str, folder: &str) -> bool {
    folder.is_empty() || path.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'))
}

fn vault_path(source: &RecordSource, root_id: VaultRootId, relative: &str) -> Option<VaultPath> {
    let root = source.roots.root(root_id)?;
    VaultPath::try_from(VaultPathInput {
        roots: &source.roots,
        raw: &format!("{}://{relative}", root.name()),
    })
    .ok()
}
