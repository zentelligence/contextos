//! The records of one folder, for a reader of many of them: ownership settled once, and each base's records read by
//! one statement.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;

use contextos_core::{
    FolderContents, FolderQuery, FolderRecords, HeldRecord, LeftOut, RecordContent, RecordEntry, RecordForm,
    RecordStoreError, UnreadableRecords, VaultPath, VaultRootId,
};
use contextos_records::{FolderRead, RecordsError, StoredRecord, VaultDatabase};

use super::catalogue::Concern;
use super::claims::{declared_in, deepest, shown};
use super::declaration::{Folder, HeldId, SqliteBase};
use super::error::RecordIssue;
use super::note::{RecordFields, RenderedNote};
use super::{VaultRecords, access};

#[cfg(test)]
thread_local! {
    /// The bases whose records this thread has asked the database about, one entry for each time, for tests of which
    /// bases a question touches.
    pub(super) static ASKED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Notes, in a test, that the records of `base` are about to be asked for.
pub(super) fn asking(base: &SqliteBase) {
    #[cfg(test)]
    ASKED.with_borrow_mut(|asked| asked.push(base.base.clone()));
    #[cfg(not(test))]
    let _ = base;
}

/// What a base whose failure is the folder's own does to a reader of it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Holder {
    /// The read is refused.
    Refuses,
    /// It is left out as any other base is, for a reader that goes on to the files.
    LeftOut,
}

/// One base to be read, and the part of the folder asked about that its records can lie in.
struct Wanted {
    base: Arc<SqliteBase>,
    folder: Folder,
}

impl Folder {
    /// The folder with its path in lower case, for comparing folders as a file system that ignores case would.
    pub(super) fn folded(&self) -> Self {
        Self {
            path: self.path.to_lowercase(),
            includes_subfolders: self.includes_subfolders,
        }
    }

    /// The part of the folder `asked` about that a record of a base of this folder can lie in.
    pub(super) fn shared_with(&self, asked: &Self) -> Option<Self> {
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
    /// Every record in the folder of `query` that a single read of its path would find, with each base left out.
    pub(super) fn records_of_folder(
        &self,
        query: &FolderQuery<'_>,
        holder: Holder,
    ) -> Result<FolderRecords, RecordIssue> {
        let root = query.folder.root_id();
        let asked = Folder {
            path: query.folder.portable_relative(),
            includes_subfolders: query.includes_subfolders,
        };
        let mut reaching = self.reaching(root, &asked, holder)?;
        let mut left_out = std::mem::take(&mut reaching.left_out);
        let found = self.of_each(
            root,
            &reaching,
            &mut left_out,
            |wanted| (&wanted.folder.path, wanted.folder.includes_subfolders),
            VaultDatabase::read_folders,
        )?;
        let (vault, catalogue) = self.catalogue(root)?;
        let mut sidecars = Sidecars::from(vault.root.path());
        let mut held = Vec::new();
        for (wanted, records) in found {
            for stored in records {
                if shown(&catalogue, &wanted.base, &stored.record.path) && !sidecars.include(&stored.record.path) {
                    held.push(HeldRecord::try_from(Reading {
                        stored,
                        base: &wanted.base,
                        form: query.form,
                    })?);
                }
            }
        }
        Ok(FolderRecords::Read {
            records: held,
            left_out,
        })
    }

    /// What a listing of `folder` shows of the records: those directly in it, and the names of the folders below
    /// which others lie. Only the bases whose folder reaches it are asked, each once.
    pub(super) fn listing_of_folder(&self, folder: &VaultPath) -> Result<FolderContents, RecordIssue> {
        let root = folder.root_id();
        let asked = Folder {
            path: folder.portable_relative(),
            includes_subfolders: true,
        };
        let mut reaching = self.reaching(root, &asked, Holder::Refuses)?;
        let mut left_out = std::mem::take(&mut reaching.left_out);
        // A listing above an unreadable base is not refused: it shows what can be told and names the rest.
        let found = self.of_each(
            root,
            &reaching,
            &mut left_out,
            |_| (&asked.path, true),
            VaultDatabase::list_folders,
        )?;
        let (vault, catalogue) = self.catalogue(root)?;
        let mut sidecars = Sidecars::from(vault.root.path());
        left_out.sort_by(|one, other| one.base.cmp(&other.base));
        let mut contents = FolderContents {
            left_out,
            ..FolderContents::default()
        };
        for (wanted, listed) in found {
            let base = &wanted.base;
            for stored in listed.records {
                if shown(&catalogue, base, &stored.record.path) && !sidecars.include(&stored.record.path) {
                    contents.records.push(HeldRecord::try_from(Reading {
                        stored,
                        base,
                        form: RecordForm::Fields,
                    })?);
                }
            }
            for path in listed.deeper {
                let below = path.strip_prefix(&asked.path).unwrap_or(&path).trim_start_matches('/');
                let Some((name, _)) = below.split_once('/') else {
                    continue;
                };
                if !contents.folders.contains(name) && shown(&catalogue, base, &path) && !sidecars.include(&path) {
                    contents.folders.insert(name.to_owned());
                }
            }
        }
        Ok(contents)
    }

    /// The bases whose records can lie in the folder `asked` about, as they now stand.
    fn reaching(&self, root: VaultRootId, asked: &Folder, holder: Holder) -> Result<Reaching, RecordIssue> {
        let (_, catalogue) = self.refreshed(root, Concern::Every)?;
        // The base the folder itself lies in, whose failure is the folder's: it is never answered as empty.
        let found = deepest(&catalogue, |declared| {
            declared
                .folder
                .as_ref()
                .is_some_and(|folder| folder.covers(&asked.path))
        });
        let holder = match holder {
            Holder::Refuses => found.transpose()?.flatten(),
            Holder::LeftOut => None,
        };
        let mut reaching = Reaching {
            holder,
            wanted: Vec::new(),
            left_out: Vec::new(),
        };
        for (path, folder, base) in declared_in(&catalogue) {
            let shared = folder.as_ref().and_then(|folder| folder.shared_with(asked));
            match (base, shared) {
                (Ok(base), Some(folder)) => reaching.wanted.push(Wanted { base, folder }),
                (Err(issue), Some(folder)) => reaching.left_out.push(LeftOut {
                    base: path,
                    area: UnreadableRecords::from(folder),
                    error: RecordStoreError::from(issue.as_ref()),
                }),
                // With no folder to tell by, a base that has been given an id may hold records anywhere.
                (Err(issue), None)
                    if folder.is_none()
                        && catalogue
                            .stated(&path)
                            .is_some_and(|stated| stated.id != HeldId::Absent) =>
                {
                    reaching.left_out.push(LeftOut {
                        base: path,
                        area: UnreadableRecords::Anywhere,
                        error: RecordStoreError::from(issue.as_ref()),
                    });
                }
                _ => {}
            }
        }
        Ok(reaching)
    }

    /// Puts one `question` to the database about every reaching base that has records there, and pairs each with its
    /// answer. A base that cannot be read is added to `left_out`, unless it is the one the folder lies in, whose
    /// failure is returned.
    fn of_each<'a, T>(
        &self,
        root: VaultRootId,
        reaching: &'a Reaching,
        left_out: &mut Vec<LeftOut>,
        part: impl Fn(&'a Wanted) -> (&'a String, bool),
        question: impl FnOnce(&mut VaultDatabase, &[FolderRead<'_>]) -> Result<Vec<Result<T, RecordsError>>, RecordsError>,
    ) -> Result<Vec<(&'a Wanted, T)>, RecordIssue> {
        let mut readable = Vec::with_capacity(reaching.wanted.len());
        for wanted in &reaching.wanted {
            match self.registered_row(root, &wanted.base) {
                Ok(Some(row)) => readable.push((wanted, row.id.clone())),
                Ok(None) => {}
                Err(issue) => reaching.leave_out(wanted, issue, left_out)?,
            }
        }
        let Some((first, _)) = readable.first() else {
            return Ok(Vec::new());
        };
        let reads: Vec<FolderRead<'_>> = readable
            .iter()
            .map(|(wanted, id)| {
                let (folder, includes_subfolders) = part(wanted);
                asking(&wanted.base);
                FolderRead {
                    id,
                    columns: &wanted.base.columns,
                    folder,
                    includes_subfolders,
                }
            })
            .collect();
        let found = self.database(root, &first.base.base)?.with(access(), |database| {
            let Some((database, _)) = database else {
                return Err(RecordsError::Missing.into());
            };
            Ok(question(database, &reads)?)
        });
        let found = match found {
            Ok(found) => found,
            Err(issue) => {
                // The database itself failed, which refuses every base read from it.
                if reaching.holder.is_some() {
                    return Err(issue.about(&first.base.base));
                }
                let issue = Arc::new(issue);
                for (wanted, _) in &readable {
                    reaching.leave_out(wanted, RecordIssue::Held(Arc::clone(&issue)), left_out)?;
                }
                return Ok(Vec::new());
            }
        };
        let mut answered = Vec::with_capacity(found.len());
        for ((wanted, _), answer) in readable.iter().zip(found) {
            match answer {
                Ok(answer) => answered.push((*wanted, answer)),
                Err(error) => {
                    reaching.leave_out(wanted, RecordIssue::from(error).about(&wanted.base.base), left_out)?;
                }
            }
        }
        Ok(answered)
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

/// The bases a question about a folder reaches, with the one the folder lies in.
struct Reaching {
    holder: Option<Arc<SqliteBase>>,
    wanted: Vec<Wanted>,
    /// The bases already known to be unreadable from what their files declare.
    left_out: Vec<LeftOut>,
}

impl Reaching {
    /// Goes on without the records of `base`, unless it is the base the folder lies in. Records that are still notes
    /// are the files they are, so nothing is left out for them.
    fn leave_out(&self, wanted: &Wanted, issue: RecordIssue, left_out: &mut Vec<LeftOut>) -> Result<(), RecordIssue> {
        let base = &wanted.base.base;
        match issue {
            RecordIssue::ImportIncomplete { .. } => Ok(()),
            issue if self.holder.as_ref().is_some_and(|holder| holder.base == *base) => Err(issue),
            issue => {
                tracing::warn!(code = issue.code(), "the records of a base could not be listed");
                left_out.push(LeftOut {
                    base: base.clone(),
                    area: UnreadableRecords::from(wanted.folder.clone()),
                    error: RecordStoreError::from(&issue),
                });
                Ok(())
            }
        }
    }
}

impl From<Folder> for UnreadableRecords {
    fn from(value: Folder) -> Self {
        Self::Folder {
            path: value.path,
            includes_subfolders: value.includes_subfolders,
        }
    }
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
pub(super) mod tests;
