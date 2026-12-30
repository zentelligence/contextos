//! What a reader of many records in one folder asks a record store for, and what it is handed.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use crate::{RecordEntry, RecordStoreError, UnreadableRecords, VaultPath};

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
    /// The records asked for that can be read.
    Read {
        /// In any order, all from one state of the store. A path that is not among them holds no record a reader is
        /// to be handed this way, and is asked about by itself when there is a file at it.
        records: Vec<HeldRecord>,
        /// Each base of the folder whose records cannot be read, which a reader must say, or refuse to go on
        /// without.
        left_out: Vec<LeftOut>,
    },
}

/// A base whose records are not among those handed over, because they cannot be read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LeftOut {
    /// The vault-relative path of the base's file.
    pub base: String,
    /// The part of the folder asked about that its records can lie in.
    pub area: UnreadableRecords,
    pub error: RecordStoreError,
}

/// What a listing of one folder shows of a store's records, all from one state of the store.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FolderContents {
    /// The records directly in the folder, their content as [`RecordContent::Fields`].
    pub records: Vec<HeldRecord>,
    /// The names of the folders directly in it below which records lie.
    pub folders: BTreeSet<String>,
    /// Why the records directly in the folder cannot be read, for a reader that goes on without them and must not
    /// take them for gone.
    pub unread: Option<RecordStoreError>,
    /// Each base in or below the folder whose records cannot be read, so that the records and folders here may not be
    /// all there are.
    pub left_out: Vec<LeftOut>,
}
