//! The records of one folder, for a reader of many of them: ownership settled once, and each base's records read by
//! one statement.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;

use contextos_core::{FolderQuery, FolderRecords, HeldRecord, RecordContent, RecordEntry, RecordForm, VaultRootId};
use contextos_records::{FolderRead, StoredRecord};

use super::catalogue::Concern;
use super::claims::{declared_in, deepest, shown};
use super::declaration::{Folder, SqliteBase};
use super::error::RecordIssue;
use super::note::{RecordFields, RenderedNote};
use super::{VaultRecords, access};

/// One base to be read, and the part of the folder asked about that its records can lie in.
struct Wanted {
    base: Arc<SqliteBase>,
    folder: Folder,
}

impl Folder {
    /// The part of the folder `asked` about that a record of a base of this folder can lie in.
    fn shared_with(&self, asked: &Self) -> Option<Self> {
        // The vault root is the empty path, which every other path lies below.
        let below = |path: &str, folder: &str| {
            path.strip_prefix(folder)
                .is_some_and(|rest| rest.starts_with('/') || (folder.is_empty() && !rest.is_empty()))
        };
        if asked.path == self.path || (self.includes_subfolders && below(&asked.path, &self.path)) {
            return Some(Self {
                path: asked.path.clone(),
                includes_subfolders: asked.includes_subfolders && self.includes_subfolders,
            });
        }
        (asked.includes_subfolders && below(&self.path, &asked.path)).then(|| self.clone())
    }
}

impl VaultRecords {
    /// Every record in the folder of `query` that a single read of its path would find.
    pub(super) fn records_of_folder(&self, query: &FolderQuery<'_>) -> Result<FolderRecords, RecordIssue> {
        let root = query.folder.root_id();
        let asked = Folder {
            path: query.folder.portable_relative(),
            includes_subfolders: query.includes_subfolders,
        };
        let (holder, wanted) = {
            let (_, catalogue) = self.refreshed(root, Concern::Every)?;
            // The base the folder itself lies in, whose failure is the folder's: it is never answered as empty.
            let holder = deepest(&catalogue, |declared| {
                declared
                    .folder
                    .as_ref()
                    .is_some_and(|folder| folder.covers(&asked.path))
            })
            .transpose()?
            .flatten();
            let wanted: Vec<Wanted> = declared_in(&catalogue)
                .into_iter()
                .filter_map(|(folder, base)| {
                    let folder = folder?.shared_with(&asked)?;
                    Some(Wanted {
                        base: base.ok()?,
                        folder,
                    })
                })
                .collect();
            (holder, wanted)
        };
        let asked = Asked {
            holder: holder.as_deref(),
            form: query.form,
        };
        Ok(FolderRecords::Read(self.read_wanted(root, &wanted, &asked)?))
    }

    fn read_wanted(
        &self,
        root: VaultRootId,
        wanted: &[Wanted],
        asked: &Asked<'_>,
    ) -> Result<Vec<HeldRecord>, RecordIssue> {
        let mut readable = Vec::with_capacity(wanted.len());
        for wanted in wanted {
            match self.registered_row(root, &wanted.base) {
                Ok(Some(row)) => readable.push((wanted, row.id.clone())),
                Ok(None) => {}
                Err(issue) => asked.leave_out(&wanted.base, issue)?,
            }
        }
        let Some((first, _)) = readable.first() else {
            return Ok(Vec::new());
        };
        let reads: Vec<FolderRead<'_>> = readable
            .iter()
            .map(|(wanted, id)| FolderRead {
                id,
                columns: &wanted.base.columns,
                folder: &wanted.folder.path,
                includes_subfolders: wanted.folder.includes_subfolders,
            })
            .collect();
        let found = self.database(root, &first.base.base)?.with(access(), |database| {
            let Some((database, _)) = database else {
                return Err(contextos_records::RecordsError::Missing.into());
            };
            Ok(database.read_folders(&reads)?)
        });
        let found = match found {
            Ok(found) => found,
            Err(issue) => {
                // The database itself failed, which refuses every base read from it.
                if asked.holder.is_some() {
                    return Err(issue.about(&first.base.base));
                }
                unlisted(&issue);
                return Ok(Vec::new());
            }
        };
        let (vault, catalogue) = self.catalogue(root)?;
        let mut sidecars = Sidecars::from(vault.root.path());
        let mut held = Vec::new();
        for ((wanted, _), records) in readable.iter().zip(found) {
            let records = match records {
                Ok(records) => records,
                Err(error) => {
                    asked.leave_out(&wanted.base, RecordIssue::from(error).about(&wanted.base.base))?;
                    continue;
                }
            };
            for stored in records {
                if shown(&catalogue, &wanted.base, &stored.record.path) && !sidecars.include(&stored.record.path) {
                    held.push(HeldRecord::try_from(Reading {
                        stored,
                        base: &wanted.base,
                        form: asked.form,
                    })?);
                }
            }
        }
        Ok(held)
    }
}

/// The notes that lie beside a `.base` file. A new base may not have been found yet, so its sidecar is also known by
/// that file, as a single read knows it. Each folder is listed once, however many records it holds.
struct Sidecars<'a> {
    root: &'a Path,
    folders: HashMap<String, HashSet<OsString>>,
}

impl<'a> From<&'a Path> for Sidecars<'a> {
    fn from(root: &'a Path) -> Self {
        Self {
            root,
            folders: HashMap::new(),
        }
    }
}

impl Sidecars<'_> {
    fn include(&mut self, note: &str) -> bool {
        let (folder, name) = note.rsplit_once('/').unwrap_or(("", note));
        if !self.folders.contains_key(folder) {
            // A folder that is not on disk, or cannot be listed, has no file beside any record.
            let bases = std::fs::read_dir(self.root.join(folder))
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .map(|entry| entry.file_name())
                .filter(|name| Path::new(name).extension().is_some_and(|extension| extension == "base"))
                .collect();
            self.folders.insert(folder.to_owned(), bases);
        }
        self.folders
            .get(folder)
            .is_some_and(|bases| bases.contains(Path::new(name).with_extension("base").as_os_str()))
    }
}

/// What was asked, as it bears on each base read for it.
struct Asked<'a> {
    holder: Option<&'a SqliteBase>,
    form: RecordForm,
}

impl Asked<'_> {
    /// Goes on without the records of `base`, unless it is the base the folder lies in. Records that are still notes
    /// are the files they are, so nothing is left out for them.
    fn leave_out(&self, base: &SqliteBase, issue: RecordIssue) -> Result<(), RecordIssue> {
        match issue {
            RecordIssue::ImportIncomplete { .. } => Ok(()),
            issue if self.holder.is_some_and(|holder| holder.base == base.base) => Err(issue),
            issue => {
                unlisted(&issue);
                Ok(())
            }
        }
    }
}

fn unlisted(issue: &RecordIssue) {
    tracing::warn!(code = issue.code(), "the records of a base could not be listed");
}

/// One stored record, to be handed over in `form`.
struct Reading<'a> {
    stored: StoredRecord,
    base: &'a SqliteBase,
    form: RecordForm,
}

impl TryFrom<Reading<'_>> for HeldRecord {
    type Error = RecordIssue;

    fn try_from(value: Reading<'_>) -> Result<Self, Self::Error> {
        let StoredRecord {
            record,
            created,
            modified,
            revision,
        } = value.stored;
        let (content, content_hash, size) = match value.form {
            // The hash and size were stored with the record, so nothing is written out to find them.
            RecordForm::Fields => (
                RecordContent::Fields {
                    fields: value.base.columns.arrange(&record.frontmatter),
                    body: record.body,
                },
                record.content_hash,
                record.size,
            ),
            RecordForm::Text => {
                let note = RenderedNote::try_from(RecordFields {
                    frontmatter: &record.frontmatter,
                    body: &record.body,
                    columns: &value.base.columns,
                })?;
                (RecordContent::Text(note.text), note.content_hash, note.size)
            }
        };
        Ok(Self {
            entry: RecordEntry {
                path: record.path,
                size,
                created,
                modified,
                revision,
                content_hash,
            },
            content,
        })
    }
}

#[cfg(test)]
#[path = "folder_test.rs"]
mod tests;
