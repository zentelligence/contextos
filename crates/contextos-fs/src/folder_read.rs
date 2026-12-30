//! A folder of notes read once: where a record store can hand over a folder's records together, a reader of many
//! notes takes their fields from it and reads only the files that are not among them.

use std::collections::HashMap;

use contextos_core::{
    FolderListing, FolderQuery, FolderRecords, HeldRecord, LeftOut, RecordContent, RecordForm, VaultEntry, VaultPath,
};

use crate::discover::confirm_folder;
use crate::record_read::RecordFailure;
use crate::record_view::RecordsBelow;
use crate::{FsError, ListDirectoryRequest, SearchFilesRequest};

/// The records of one folder, as they stood at one moment, by vault-relative path.
#[derive(Debug, Default)]
pub struct FolderNotes {
    records: HashMap<String, HeldRecord>,
    /// The largest text a single read of this vault takes.
    max_read_bytes: u64,
}

impl FolderNotes {
    /// Takes the record at `path`, when the store handed one over that a single read would also have read.
    pub fn take(&mut self, path: &str) -> Option<HeldRecord> {
        let record = self.records.remove(path)?;
        let text = match &record.content {
            RecordContent::Fields { body, .. } => body,
            RecordContent::Text(text) => text,
        };
        // A single read refuses these, so a reader of many must not be handed them either.
        (record.entry.size <= self.max_read_bytes && !text.contains('\0')).then_some(record)
    }

    fn paths(&self) -> Vec<String> {
        self.records.keys().cloned().collect()
    }
}

/// The paths a search of a folder found, with the records among them that have already been read.
#[derive(Debug, Default)]
pub struct FolderSearch {
    /// As [`crate::Filesystem::search_files`] reports them.
    pub paths: Vec<String>,
    pub notes: FolderNotes,
    /// The bases of the folder whose records cannot be read, and so are not among the paths unless a file is there.
    pub left_out: Vec<LeftOut>,
}

impl crate::Filesystem {
    /// Searches as [`crate::Filesystem::search_files`] does, and hands over the records of the folder, so that they
    /// are read once rather than listed and then read one at a time.
    ///
    /// # Errors
    ///
    /// As [`crate::Filesystem::search_files`].
    pub fn search_folder(&self, request: &SearchFilesRequest) -> Result<FolderSearch, FsError> {
        self.authorise(&request.path)?;
        self.refuse_record_as_folder(&request.path)?;
        let Some((notes, left_out)) = self.read_folder_notes(&request.path, true)? else {
            return Ok(FolderSearch {
                paths: self.search_files(request)?,
                ..FolderSearch::default()
            });
        };
        let folder = request.path.portable_relative();
        let prefix = if folder.is_empty() {
            String::new()
        } else {
            format!("{folder}/")
        };
        let below: RecordsBelow = notes
            .records
            .iter()
            .filter_map(|(path, record)| Some((path.strip_prefix(&prefix)?, &record.entry)))
            .collect();
        confirm_folder(&request.path, &below)?;
        Ok(FolderSearch {
            paths: self.search_among(request, &below)?,
            notes,
            left_out,
        })
    }

    /// Lists a folder as [`Filesystem::list_directory`](crate::Filesystem::list_directory) does, with the fields of
    /// each record shown that a single read would read, asking the record store for the folder once. A store that
    /// cannot say at once lists the folder the ordinary way, and each record is then read by itself.
    pub(crate) fn listing_with_fields(&self, path: &VaultPath) -> Result<FolderListing, FsError> {
        self.authorise(path)?;
        let ordinary = || {
            let request = ListDirectoryRequest { path: path.clone() };
            Ok(FolderListing {
                entries: self
                    .list_directory(&request)?
                    .entries
                    .into_iter()
                    .map(VaultEntry::from)
                    .collect(),
                fields: HashMap::new(),
                unread: None,
            })
        };
        let Some(store) = &self.records else {
            return ordinary();
        };
        let Some(contents) = store
            .list_folder(path)
            .map_err(|error| FsError::from(RecordFailure { path, error }))?
        else {
            return ordinary();
        };
        let entries = self.entries_with(path, &contents, false)?;
        let entries = self.shown(path, entries)?;
        let mut notes = self.folder_notes(path, contents.records)?;
        let fields = notes
            .paths()
            .into_iter()
            .filter_map(|path| {
                let RecordContent::Fields { fields, .. } = notes.take(&path)?.content else {
                    return None;
                };
                Some((path.rsplit('/').next()?.to_owned(), fields))
            })
            .collect();
        Ok(FolderListing {
            entries: entries.into_iter().map(VaultEntry::from).collect(),
            fields,
            unread: contents.unread,
        })
    }

    fn folder_notes(&self, folder: &VaultPath, records: Vec<HeldRecord>) -> Result<FolderNotes, FsError> {
        Ok(FolderNotes {
            max_read_bytes: self.limits(folder)?.max_read_bytes,
            records: records
                .into_iter()
                .map(|record| (record.entry.path.clone(), record))
                .collect(),
        })
    }

    /// The records of the folder `path`, already authorised, or `None` when the store cannot hand them over at once.
    fn read_folder_notes(
        &self,
        path: &VaultPath,
        includes_subfolders: bool,
    ) -> Result<Option<(FolderNotes, Vec<LeftOut>)>, FsError> {
        let Some(store) = &self.records else {
            return Ok(None);
        };
        let query = FolderQuery {
            folder: path,
            includes_subfolders,
            form: RecordForm::Fields,
        };
        match store
            .read_folder(&query)
            .map_err(|error| FsError::from(RecordFailure { path, error }))?
        {
            FolderRecords::ReadSingly => Ok(None),
            FolderRecords::Read { records, left_out } => Ok(Some((self.folder_notes(path, records)?, left_out))),
        }
    }
}

#[cfg(test)]
#[path = "folder_read_test.rs"]
mod tests;
