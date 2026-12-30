//! What a reader of many records in one folder asks a record store for, and what it is handed.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use crate::{RecordEntry, VaultPath};

/// The form a record's content is wanted in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordForm {
    /// Its fields and body, for a reader that would otherwise parse the note text.
    Fields,
    /// Its note text, for a reader that needs the text itself.
    Text,
}

/// The records a reader of many asks for.
#[derive(Clone, Copy, Debug)]
pub struct FolderQuery<'a> {
    /// The folder, already confined to its vault root.
    pub folder: &'a VaultPath,
    /// Whether the records of the folders below it are wanted too.
    pub includes_subfolders: bool,
    pub form: RecordForm,
}

/// A record's content, in the form asked for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RecordContent {
    /// The frontmatter and body a parse of the note text would give.
    Fields { fields: Map<String, Value>, body: String },
    /// The note text.
    Text(String),
}

/// One record of a folder. Its entry is what a single read of its path reports.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeldRecord {
    pub entry: RecordEntry,
    pub content: RecordContent,
}

/// How a store answers a question about a folder's records.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FolderRecords {
    /// The store has no way to read a folder at once: each path is asked about by itself.
    ReadSingly,
    /// Every record asked for, in any order, all from one state of the store. A path that is not among them holds no
    /// record a reader is to be handed this way, and is asked about by itself when there is a file at it.
    Read(Vec<HeldRecord>),
}

/// What a listing of one folder shows of a store's records, all from one state of the store.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FolderContents {
    /// The records directly in the folder, their content as [`RecordContent::Fields`].
    pub records: Vec<HeldRecord>,
    /// The names of the folders directly in it below which records lie.
    pub folders: BTreeSet<String>,
}
