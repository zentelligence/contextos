//! The records below one folder, arranged as the files and folders that enumeration surfaces show.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use contextos_core::{RecordEntry, VaultPath};

use crate::record_read::RecordFailure;
use crate::{DirectoryEntry, EntryKind, Filesystem, FsError};

/// Records keyed by their path below the folder, with `/` separators. Empty when no store is attached.
#[derive(Debug, Default)]
pub(crate) struct RecordsBelow {
    files: BTreeMap<String, RecordEntry>,
}

impl<'a> FromIterator<(&'a str, &'a RecordEntry)> for RecordsBelow {
    fn from_iter<I: IntoIterator<Item = (&'a str, &'a RecordEntry)>>(records: I) -> Self {
        Self {
            files: records
                .into_iter()
                .map(|(path, entry)| (path.to_owned(), entry.clone()))
                .collect(),
        }
    }
}

impl RecordsBelow {
    pub(crate) fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub(crate) fn file(&self, relative: &str) -> Option<&RecordEntry> {
        self.files.get(relative)
    }

    pub(crate) fn files(&self) -> impl Iterator<Item = (&str, &RecordEntry)> {
        self.files.iter().map(|(path, entry)| (path.as_str(), entry))
    }

    /// Every folder a record lies in, below the folder itself.
    pub(crate) fn folders(&self) -> BTreeSet<&str> {
        self.files
            .keys()
            .flat_map(|path| path.match_indices('/').map(|(end, _)| &path[..end]))
            .collect()
    }

    /// Whether a record lies below `relative`; the empty path is the folder itself.
    pub(crate) fn holds_folder(&self, relative: &str) -> bool {
        self.within(relative).next().is_some()
    }

    /// The records below `relative`, keyed by their path below it.
    fn within<'a>(&'a self, relative: &str) -> impl Iterator<Item = (&'a str, &'a RecordEntry)> {
        let prefix = if relative.is_empty() {
            String::new()
        } else {
            format!("{relative}/")
        };
        self.files
            .range::<str, _>((Bound::Included(prefix.as_str()), Bound::Unbounded))
            .map_while(move |(path, entry)| path.strip_prefix(&prefix).map(|rest| (rest, entry)))
    }

    /// The direct children of `relative`: `disk` with the records and the folders above them added, each name once.
    /// A record replaces a file of its name; a directory on disk stays, since it holds other things.
    pub(crate) fn merge(&self, relative: &str, disk: Vec<DirectoryEntry>, include_sizes: bool) -> Vec<DirectoryEntry> {
        let mut entries: BTreeMap<String, DirectoryEntry> =
            disk.into_iter().map(|entry| (entry.name.clone(), entry)).collect();
        for (rest, record) in self.within(relative) {
            let (name, kind) = match rest.split_once('/') {
                Some((folder, _)) => (folder, EntryKind::Directory),
                None => (rest, EntryKind::File),
            };
            if entries.get(name).is_some_and(|held| held.kind == EntryKind::Directory) {
                continue;
            }
            let file = (kind == EntryKind::File).then_some(record);
            entries.insert(
                name.to_owned(),
                DirectoryEntry {
                    name: name.to_owned(),
                    kind,
                    size: include_sizes.then(|| file.map_or(0, |record| record.size)),
                    modified: file.map(|record| record.modified),
                },
            );
        }
        entries.into_values().collect()
    }
}

impl Filesystem {
    /// The records below the folder `path`, which the caller has already authorised.
    pub(crate) fn records_below(&self, path: &VaultPath) -> Result<RecordsBelow, FsError> {
        let Some(store) = &self.records else {
            return Ok(RecordsBelow::default());
        };
        let folder = path.portable_relative();
        let prefix = if folder.is_empty() {
            String::new()
        } else {
            format!("{folder}/")
        };
        let files = store
            .list(path.root_id())
            .map_err(|error| FsError::from(RecordFailure { path, error }))?
            .into_iter()
            .filter_map(|entry| {
                let rest = entry.path.strip_prefix(&prefix)?.to_owned();
                Some((rest, entry))
            })
            .collect();
        Ok(RecordsBelow { files })
    }
}
