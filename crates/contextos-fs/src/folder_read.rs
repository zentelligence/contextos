//! A folder of notes read once: where a record store can hand over a folder's records together, a reader of many
//! notes takes their fields from it and reads only the files that are not among them.

use std::collections::HashMap;

use serde_json::{Map, Value};

use contextos_core::{FolderQuery, FolderRecords, HeldRecord, RecordContent, RecordForm, VaultPath};

use crate::discover::confirm_folder;
use crate::record_read::RecordFailure;
use crate::record_view::RecordsBelow;
use crate::{FsError, SearchFilesRequest};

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
}

/// The paths a search of a folder found, with the records among them that have already been read.
#[derive(Debug, Default)]
pub struct FolderSearch {
    /// As [`crate::Filesystem::search_files`] reports them.
    pub paths: Vec<String>,
    pub notes: FolderNotes,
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
        let Some(notes) = self.read_folder_notes(&request.path, true)? else {
            return Ok(FolderSearch {
                paths: self.search_files(request)?,
                notes: FolderNotes::default(),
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
        })
    }

    /// The frontmatter of each record directly in `folder` that a single read would read, by file name. Nothing when
    /// the records cannot be handed over together: each is then read by itself, which says why if it cannot be.
    pub(crate) fn record_fields(&self, folder: &VaultPath) -> HashMap<String, Map<String, Value>> {
        if self.authorise(folder).is_err() {
            return HashMap::new();
        }
        let Ok(Some(mut notes)) = self.read_folder_notes(folder, false) else {
            return HashMap::new();
        };
        let paths: Vec<String> = notes.records.keys().cloned().collect();
        paths
            .into_iter()
            .filter_map(|path| {
                let RecordContent::Fields { fields, .. } = notes.take(&path)?.content else {
                    return None;
                };
                let name = path.rsplit('/').next()?.to_owned();
                Some((name, fields))
            })
            .collect()
    }

    /// The records of the folder `path`, already authorised, or `None` when the store cannot hand them over at once.
    fn read_folder_notes(&self, path: &VaultPath, includes_subfolders: bool) -> Result<Option<FolderNotes>, FsError> {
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
            FolderRecords::Read(records) => Ok(Some(FolderNotes {
                max_read_bytes: self.limits(path)?.max_read_bytes,
                records: records
                    .into_iter()
                    .map(|record| (record.entry.path.clone(), record))
                    .collect(),
            })),
        }
    }
}

#[cfg(test)]
#[path = "folder_read_test.rs"]
mod tests;
