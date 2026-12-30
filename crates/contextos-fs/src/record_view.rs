//! The records below one folder, arranged as the files and folders that enumeration surfaces show.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use contextos_core::{FolderContents, LeftOut, RecordEntry, VaultPath};
use time::UtcOffset;

use crate::record_read::RecordFailure;
use crate::{DirectoryEntry, EntryKind, Filesystem, FsError};

/// Records keyed by their path below the folder, with `/` separators. Empty when no store is attached.
#[derive(Debug, Default)]
pub(crate) struct RecordsBelow {
    files: BTreeMap<String, RecordEntry>,
    /// Each base of the folder whose records cannot be read, and so are not among these.
    left_out: Vec<LeftOut>,
}

impl<'a> FromIterator<(&'a str, &'a RecordEntry)> for RecordsBelow {
    fn from_iter<I: IntoIterator<Item = (&'a str, &'a RecordEntry)>>(records: I) -> Self {
        Self {
            files: records
                .into_iter()
                .map(|(path, entry)| (path.to_owned(), entry.clone()))
                .collect(),
            left_out: Vec::new(),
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

    /// Each base of the folder whose records cannot be read.
    pub(crate) fn left_out(&self) -> &[LeftOut] {
        &self.left_out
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
    pub(crate) fn merge(&self, relative: &str, disk: Vec<DirectoryEntry>, include_sizes: bool) -> Vec<DirectoryEntry> {
        let mut entries: BTreeMap<String, DirectoryEntry> =
            disk.into_iter().map(|entry| (entry.name.clone(), entry)).collect();
        for (rest, record) in self.within(relative) {
            let (name, kind) = match rest.split_once('/') {
                Some((folder, _)) => (folder, EntryKind::Directory),
                None => (rest, EntryKind::File),
            };
            let file = (kind == EntryKind::File).then_some(record);
            add_child(
                &mut entries,
                DirectoryEntry {
                    name: name.to_owned(),
                    kind,
                    size: include_sizes.then(|| file.map_or(0, |record| record.size)),
                    modified: file.map(|record| record.modified.to_offset(UtcOffset::UTC)),
                },
            );
        }
        entries.into_values().collect()
    }
}

/// Adds what the record store shows to the children found on disk. A record replaces a file of its name; a
/// directory on disk stays, since it holds other things.
fn add_child(entries: &mut BTreeMap<String, DirectoryEntry>, child: DirectoryEntry) {
    if entries
        .get(&child.name)
        .is_some_and(|held| held.kind == EntryKind::Directory)
    {
        return;
    }
    entries.insert(child.name.clone(), child);
}

/// The direct children of a folder: `disk` with the records directly in it, and the folders records lie in, added.
pub(crate) fn merged(disk: Vec<DirectoryEntry>, contents: &FolderContents, include_sizes: bool) -> Vec<DirectoryEntry> {
    let mut entries: BTreeMap<String, DirectoryEntry> =
        disk.into_iter().map(|entry| (entry.name.clone(), entry)).collect();
    for record in &contents.records {
        let path = &record.entry.path;
        let child = DirectoryEntry {
            name: path.rsplit('/').next().unwrap_or(path).to_owned(),
            kind: EntryKind::File,
            size: include_sizes.then_some(record.entry.size),
            modified: Some(record.entry.modified.to_offset(UtcOffset::UTC)),
        };
        add_child(&mut entries, child);
    }
    for name in &contents.folders {
        let child = DirectoryEntry {
            name: name.clone(),
            kind: EntryKind::Directory,
            size: include_sizes.then_some(0),
            modified: None,
        };
        add_child(&mut entries, child);
    }
    entries.into_values().collect()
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
        let listing = store
            .listing(path.root_id())
            .map_err(|error| FsError::from(RecordFailure { path, error }))?;
        let files = listing
            .records
            .into_iter()
            .filter_map(|entry| {
                let rest = entry.path.strip_prefix(&prefix)?.to_owned();
                Some((rest, entry))
            })
            .collect();
        let left_out = listing
            .left_out
            .into_iter()
            .filter(|base| base.area.overlaps(&folder, true))
            .collect();
        Ok(RecordsBelow { files, left_out })
    }
}
