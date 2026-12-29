//! Records held in SQLite, served at vault paths: the adapter that joins each vault's SQLite bases to the filesystem's
//! record port.
//!
//! A base's sidecar says whether it keeps its records in SQLite; the folder its filters name says which paths are its
//! records: every `.md` path there except each folder's `index.md`, any base's sidecar, and the paths of a base of a
//! narrower folder. A record reads as the note text rendered from its stored fields.
//!
//! A base's database has a permanent id, which the sidecar holds, so renaming the two files changes nothing but the
//! path the database records as its owner, at the next write.

mod base_files;
mod catalogue;
mod database;
mod declaration;
mod discovery;
mod error;
mod identity;
mod note;
mod notes;
mod router;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};

use contextos_core::{
    Clock, DeleteMode, DeleteMutation, DeleteOutcome, MoveMutation, MoveOutcome, NoteCustody, RecordEntry,
    RecordListing, RecordScope, RecordStore, RecordStoreError, RecordText, UnreadableRecords, VaultPath, VaultRootId,
    VaultSet, WriteMutation, WriteOutcome,
};
use contextos_fs::Filesystem;
use contextos_records::{Record, RecordsError, StoredRecord};

use self::catalogue::{Catalogue, Concern};
use self::database::Databases;
use self::declaration::{Declaration, Declared, DeclaringVault, Folder, SqliteBase};
pub(crate) use self::error::RecordIssue;
use self::note::{CheckedRecord, RecordFields, RenderedNote, SubmittedNote};
pub(crate) use self::router::NoteRouter;
use crate::server::{RoutedMutationService, VaultClock};

/// What the record store is built from.
pub(crate) struct VaultRecordsConfig {
    pub(crate) roots: VaultSet,
    /// The plain files of every vault, with no record store attached.
    pub(crate) files: Filesystem,
    /// Each vault's state directory, in configuration order.
    pub(crate) state_directories: Vec<PathBuf>,
    pub(crate) clock: VaultClock,
}

/// The records of every vault's SQLite bases.
#[derive(Debug)]
pub(crate) struct VaultRecords {
    roots: VaultSet,
    files: Filesystem,
    clock: VaultClock,
    vaults: Vec<(PathBuf, Mutex<Catalogue>)>,
    databases: Databases,
    unreported: Mutex<notes::Unreported>,
    /// The write pipeline, which the sidecar stamp goes through. Weak, since the pipeline reads through this store.
    writer: OnceLock<Weak<RoutedMutationService>>,
}

/// A vault-relative path with its vault.
#[derive(Clone, Copy)]
struct At<'a> {
    root: VaultRootId,
    path: &'a str,
}

/// A base that keeps records, or cannot be served, with the folder it names.
type DeclaredBase = (Option<Folder>, Result<Arc<SqliteBase>, Arc<RecordIssue>>);

/// The records below a folder, with the base they belong to.
type RecordsOfBase = Option<(Arc<SqliteBase>, Vec<String>)>;

/// The one SQLite base a path or folder belongs to.
type Governing = Option<Arc<SqliteBase>>;

impl From<VaultRecordsConfig> for VaultRecords {
    fn from(value: VaultRecordsConfig) -> Self {
        Self {
            roots: value.roots,
            files: value.files,
            clock: value.clock,
            vaults: value
                .state_directories
                .into_iter()
                .map(|directory| (directory, Mutex::default()))
                .collect(),
            databases: Databases::default(),
            unreported: Mutex::default(),
            writer: OnceLock::new(),
        }
    }
}

impl VaultRecords {
    /// Gives the store the write pipeline, once it has been composed over the store.
    pub(crate) fn write_through(&self, writer: &Arc<RoutedMutationService>) {
        // Set once, as the server is composed.
        let _ = self.writer.set(Arc::downgrade(writer));
    }

    /// Refuses a base whose declaration cannot be served, whatever paths it holds.
    ///
    /// # Errors
    ///
    /// Returns why the base cannot be used.
    pub(crate) fn check_base(&self, base: &VaultPath) -> Result<(), RecordStoreError> {
        let relative = base.portable_relative();
        let root = base.root_id();
        let declared = {
            let (vault, mut catalogue) = self.catalogue(root)?;
            catalogue.watch(&relative);
            catalogue.refresh(vault, Concern::Path(&relative));
            catalogue
                .bases()
                .find(|(path, _)| *path == relative)
                .map(|(_, declared)| (declared.declaration.clone(), declared.copy))
        };
        if let Some((_, true)) = declared {
            return Err(RecordIssue::DatabaseShared { base: relative }.into());
        }
        match declared.map(|(declaration, _)| declaration) {
            Some(Declaration::Unusable(issue)) => Err(issue.as_ref().into()),
            Some(Declaration::Sqlite(sqlite)) => Ok(self.with_database(root, &sqlite, |_| Ok(()))?),
            Some(Declaration::Notes) | None => Ok(()),
        }
    }

    /// Whether the base keeps its records in SQLite.
    ///
    /// # Errors
    ///
    /// As [`Self::check_base`].
    pub(crate) fn keeps_in_sqlite(&self, base: &VaultPath) -> Result<bool, RecordStoreError> {
        self.check_base(base)?;
        let relative = base.portable_relative();
        let (_, catalogue) = self.catalogue(base.root_id())?;
        Ok(catalogue
            .bases()
            .any(|(path, declared)| path == relative && matches!(declared.declaration, Declaration::Sqlite(_))))
    }

    /// The highest key number the base's database has stored under `prefix`, or 0 for a new base.
    ///
    /// # Errors
    ///
    /// Returns why the database cannot be used.
    pub(crate) fn last_key(&self, base: &VaultPath, prefix: &str) -> Result<u64, RecordStoreError> {
        let relative = base.portable_relative();
        let sqlite = {
            let (_, catalogue) = self.catalogue(base.root_id())?;
            catalogue
                .bases()
                .find(|(path, _)| *path == relative)
                .and_then(|(_, declared)| match &declared.declaration {
                    Declaration::Sqlite(sqlite) => Some(Arc::clone(sqlite)),
                    Declaration::Notes | Declaration::Unusable(_) => None,
                })
        };
        let Some(sqlite) = sqlite else {
            return Ok(0);
        };
        Ok(self.with_database(base.root_id(), &sqlite, |records| {
            Ok(records.map_or(Ok(0), |records| records.last_key(prefix))?)
        })?)
    }

    /// Refuses a record path for `base` that is not the base's own: for a SQLite base, one outside its records, and
    /// for a base of notes, one among a SQLite base's records.
    ///
    /// # Errors
    ///
    /// Returns [`RecordIssue::OutsideScope`], or why the base holding the path cannot be used.
    pub(crate) fn check_placement(&self, base: &VaultPath, note: &VaultPath) -> Result<(), RecordStoreError> {
        let sqlite = self.keeps_in_sqlite(base)?;
        let relative = base.portable_relative();
        let path = note.portable_relative();
        let holder = self.governing(At {
            root: note.root_id(),
            path: &path,
        })?;
        let fits = match holder {
            Some(holder) => sqlite && holder.base == relative && note.root_id() == base.root_id(),
            None => !sqlite,
        };
        if fits {
            Ok(())
        } else {
            Err(RecordIssue::OutsideScope { base: relative, path }.into())
        }
    }

    fn forget_catalogues(&self) {
        for (_, catalogue) in &self.vaults {
            *catalogue.lock().unwrap_or_else(PoisonError::into_inner) = Catalogue::default();
        }
    }

    fn vault(&self, root: VaultRootId) -> Option<(DeclaringVault<'_>, &Mutex<Catalogue>)> {
        let index = usize::try_from(root).ok()?;
        let (state_directory, catalogue) = self.vaults.get(index)?;
        Some((
            DeclaringVault {
                files: &self.files,
                roots: &self.roots,
                root: self.roots.root(root)?,
                state_directory,
            },
            catalogue,
        ))
    }

    fn catalogue(&self, root: VaultRootId) -> Result<(DeclaringVault<'_>, MutexGuard<'_, Catalogue>), RecordIssue> {
        let (vault, catalogue) = self.vault(root).ok_or_else(|| RecordIssue::UnreadableDeclaration {
            base: "a vault that is not configured".to_owned(),
        })?;
        Ok((vault, catalogue.lock().unwrap_or_else(PoisonError::into_inner)))
    }

    /// Takes note of a `.base` file being asked about, which is how one made through the server is found.
    fn notice(&self, path: &VaultPath) {
        let relative = path.portable_relative();
        if Path::new(&relative)
            .extension()
            .is_some_and(|extension| extension == "base")
            && let Ok((_, mut catalogue)) = self.catalogue(path.root_id())
        {
            catalogue.watch(&relative);
        }
    }

    /// The SQLite base whose records include `at`, or `None` when it is not a record path.
    fn governing(&self, at: At<'_>) -> Result<Governing, RecordIssue> {
        if !record_name(at.path) {
            return Ok(None);
        }
        let (vault, mut catalogue) = self.catalogue(at.root)?;
        catalogue.refresh(vault, Concern::Path(at.path));
        let holder = deepest(&catalogue, |declared| {
            declared.folder.as_ref().is_some_and(|folder| folder.holds(at.path))
        });
        // A new base may not have been found yet, so a sidecar is also known by the `.base` file beside it.
        match holder {
            Some(_)
                if catalogue.is_sidecar(at.path)
                    || vault.root.path().join(at.path).with_extension("base").is_file() =>
            {
                Ok(None)
            }
            Some(holder) => holder,
            None => Ok(None),
        }
    }

    /// The stored record at exactly `path` with the text it reads as, or `None` when there is none.
    fn stored(
        &self,
        root: VaultRootId,
        base: &SqliteBase,
        path: &str,
    ) -> Result<Option<(StoredRecord, RenderedNote)>, RecordIssue> {
        let stored = self.with_database(root, base, |records| match records.map(|records| records.get(path)) {
            None | Some(Err(RecordsError::NotFound { .. })) => Ok(None),
            Some(result) => Ok(Some(result?)),
        })?;
        // The database compares paths without regard to case; the vault does not.
        stored
            .filter(|stored| stored.record.path == path)
            .map(|stored| {
                let note = RenderedNote::try_from(RecordFields {
                    frontmatter: &stored.record.frontmatter,
                    body: &stored.record.body,
                    columns: &base.columns,
                })?;
                Ok((stored, note))
            })
            .transpose()
    }

    /// The base a record mutation at `path` belongs to.
    fn claimed(&self, path: &VaultPath) -> Result<(Arc<SqliteBase>, String), RecordIssue> {
        let relative = path.portable_relative();
        let at = At {
            root: path.root_id(),
            path: &relative,
        };
        match self.governing(at)? {
            Some(base) => Ok((base, relative)),
            None => Err(RecordsError::NotFound {
                base: "no base".to_owned(),
                path: relative,
            }
            .into()),
        }
    }

    /// Every SQLite base of the vault root with the paths of its records, as the bases now stand.
    fn every_base(&self, root: VaultRootId) -> Result<Vec<Arc<SqliteBase>>, RecordIssue> {
        let (vault, mut catalogue) = self.catalogue(root)?;
        catalogue.refresh(vault, Concern::Every);
        Ok(catalogue
            .bases()
            .filter_map(|(_, declared)| match &declared.declaration {
                Declaration::Sqlite(base) if !declared.copy => Some(Arc::clone(base)),
                Declaration::Sqlite(_) | Declaration::Notes | Declaration::Unusable(_) => None,
            })
            .collect())
    }

    /// Every base of the vault root that keeps records in SQLite, or declares that it does and cannot be served, with
    /// its folder. A base whose folder another claims too cannot be served.
    fn declared_bases(&self, root: VaultRootId) -> Result<Vec<DeclaredBase>, RecordIssue> {
        let (vault, mut catalogue) = self.catalogue(root)?;
        catalogue.refresh(vault, Concern::Every);
        Ok(catalogue
            .bases()
            .filter_map(|(path, declared)| {
                let folder = declared.folder.clone();
                let base = match &declared.declaration {
                    Declaration::Notes => return None,
                    // A copy makes nothing unreadable where the original, or another base, holds the folder.
                    _ if declared.copy => {
                        let held_otherwise = folder.as_ref().is_some_and(|folder| {
                            matches!(
                                deepest(&catalogue, |other| {
                                    other.folder.as_ref().is_some_and(|other| other.covers(&folder.path))
                                }),
                                Some(Ok(Some(_)))
                            )
                        });
                        if held_otherwise {
                            return None;
                        }
                        Err(Arc::new(RecordIssue::DatabaseShared { base: path.to_owned() }))
                    }
                    Declaration::Unusable(issue) => Err(Arc::clone(issue)),
                    Declaration::Sqlite(base) => {
                        let holder = folder.as_ref().and_then(|folder| {
                            deepest(&catalogue, |other| {
                                other.folder.as_ref().is_some_and(|other| other.covers(&folder.path))
                            })
                        });
                        match holder {
                            Some(Err(issue)) => Err(Arc::new(issue)),
                            _ => Ok(Arc::clone(base)),
                        }
                    }
                };
                Some((folder, base))
            })
            .collect())
    }

    /// The records of `base` that are its own to show: not an index, a sidecar, or a path a narrower base holds.
    fn entries_of(&self, root: VaultRootId, base: &SqliteBase) -> Result<Vec<RecordEntry>, RecordIssue> {
        let entries = self.with_database(root, base, |records| {
            Ok(records
                .map(|records| records.entries())
                .transpose()?
                .unwrap_or_default())
        })?;
        let (_, catalogue) = self.catalogue(root)?;
        Ok(entries
            .into_iter()
            .filter(|entry| {
                record_name(&entry.path)
                    && !catalogue.is_sidecar(&entry.path)
                    && deepest(&catalogue, |declared| {
                        declared.folder.as_ref().is_some_and(|folder| folder.holds(&entry.path))
                    })
                    .is_some_and(|holder| matches!(holder, Ok(Some(holder)) if holder.base == base.base))
            })
            .map(|entry| RecordEntry {
                path: entry.path,
                size: entry.size,
                created: entry.created,
                modified: entry.modified,
                revision: entry.revision,
                content_hash: entry.content_hash,
            })
            .collect())
    }

    /// The records below the folder at `folder`, which must all belong to one base.
    fn below(&self, folder: &VaultPath) -> Result<RecordsOfBase, RecordIssue> {
        let root = folder.root_id();
        let prefix = format!("{}/", folder.portable_relative());
        let mut found = None;
        for base in self.every_base(root)? {
            let paths: Vec<String> = self
                .entries_of(root, &base)?
                .into_iter()
                .map(|entry| entry.path)
                .filter(|path| path.starts_with(&prefix))
                .collect();
            if paths.is_empty() {
                continue;
            }
            if found.replace((base, paths)).is_some() {
                return Err(RecordIssue::FolderSpansBases {
                    folder: folder.portable_relative(),
                });
            }
        }
        Ok(found)
    }
}

/// Whether a path is named as a record can be: a `.md` file that is not a folder's managed index.
fn record_name(path: &str) -> bool {
    let path = Path::new(path);
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        && path
            .file_name()
            .is_some_and(|name| !name.eq_ignore_ascii_case("index.md"))
}

/// The base of the narrowest folder among those `applies` selects, when it is one that keeps records in SQLite or
/// cannot be served. A base of notes claims nothing, so it narrows nothing. At one depth a stranded sidecar comes
/// before a base, and a base before a copy of one.
fn deepest(catalogue: &Catalogue, applies: impl Fn(&Declared) -> bool) -> Option<Result<Governing, RecordIssue>> {
    let mut narrowest: Option<(Claim, &str, &Declared)> = None;
    let mut shared = None;
    for (base, declared) in catalogue.bases() {
        if matches!(declared.declaration, Declaration::Notes) || !applies(declared) {
            continue;
        }
        let Some(folder) = declared.folder.as_ref() else {
            continue;
        };
        let claim = Claim {
            depth: folder.path.len(),
            standing: Standing::from(declared),
        };
        match narrowest {
            Some((strongest, _, _)) if claim < strongest => {}
            Some((strongest, other, _)) if claim == strongest => shared = Some((other, base)),
            _ => {
                narrowest = Some((claim, base, declared));
                shared = None;
            }
        }
    }
    let (claim, base, declared) = narrowest?;
    if claim.standing == Standing::Copy {
        return Some(Err(RecordIssue::DatabaseShared { base: base.to_owned() }));
    }
    Some(match (shared, &declared.declaration) {
        (Some((base, other)), _) => Err(RecordIssue::FolderShared {
            base: base.to_owned(),
            other: other.to_owned(),
        }),
        (None, Declaration::Unusable(issue)) => Err(RecordIssue::Held(Arc::clone(issue))),
        (None, Declaration::Sqlite(sqlite)) => Ok(Some(Arc::clone(sqlite))),
        (None, Declaration::Notes) => Ok(None),
    })
}

/// How strong a base's claim to a folder is: the narrower folder first, then what kind of claimant it is.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Claim {
    depth: usize,
    standing: Standing,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Standing {
    Copy,
    Base,
    Stranded,
}

impl From<&Declared> for Standing {
    fn from(declared: &Declared) -> Self {
        let stranded = matches!(&declared.declaration, Declaration::Unusable(issue)
            if matches!(issue.as_ref(), RecordIssue::SidecarStranded { .. }));
        if stranded {
            Self::Stranded
        } else if declared.copy {
            Self::Copy
        } else {
            Self::Base
        }
    }
}

impl RecordStore for VaultRecords {
    fn scope(&self, path: &VaultPath) -> Result<Option<RecordScope>, RecordStoreError> {
        self.notice(path);
        let relative = path.portable_relative();
        let at = At {
            root: path.root_id(),
            path: &relative,
        };
        let Some(base) = self.governing(at)? else {
            return Ok(None);
        };
        self.with_database(at.root, &base, |_| Ok(()))?;
        Ok(Some(RecordScope::from(base.base.clone())))
    }

    fn custody(&self, path: &VaultPath) -> Result<NoteCustody, RecordStoreError> {
        self.note_custody(path)
    }

    fn read(&self, path: &VaultPath) -> Result<Option<RecordText>, RecordStoreError> {
        self.notice(path);
        let relative = path.portable_relative();
        let at = At {
            root: path.root_id(),
            path: &relative,
        };
        let Some(base) = self.governing(at)? else {
            return Ok(None);
        };
        Ok(self
            .stored(at.root, &base, &relative)?
            .map(|(stored, note)| RecordText {
                entry: RecordEntry {
                    path: stored.record.path,
                    size: note.size,
                    created: stored.created,
                    modified: stored.modified,
                    revision: stored.revision,
                    content_hash: note.content_hash,
                },
                content: note.text,
            }))
    }

    fn check_folder(&self, folder: &VaultPath) -> Result<(), RecordStoreError> {
        let relative = folder.portable_relative();
        let root = folder.root_id();
        let holder = {
            let (vault, mut catalogue) = self.catalogue(root)?;
            catalogue.refresh(vault, Concern::Path(&relative));
            deepest(&catalogue, |declared| {
                declared.folder.as_ref().is_some_and(|folder| folder.covers(&relative))
            })
        };
        if let Some(base) = holder.transpose()?.flatten() {
            self.entries_of(root, &base)?;
        }
        Ok(())
    }

    fn list(&self, root: VaultRootId) -> Result<Vec<RecordEntry>, RecordStoreError> {
        Ok(self.listing(root)?.records)
    }

    fn listing(&self, root: VaultRootId) -> Result<RecordListing, RecordStoreError> {
        let declared = self.declared_bases(root)?;
        let mut listing = RecordListing::default();
        for (folder, declaration) in declared {
            // One base that cannot be read leaves the rest of the vault listed; its own folder refuses.
            let issue = match declaration {
                Ok(base) => match self.entries_of(root, &base) {
                    Ok(found) => {
                        listing.records.extend(found);
                        continue;
                    }
                    // Its records are still the notes they were, and there is no database to hold any other.
                    Err(RecordIssue::ImportRequired { .. }) => continue,
                    Err(issue) => issue,
                },
                Err(issue) => RecordIssue::Held(issue),
            };
            tracing::warn!(code = issue.code(), "the records of a base could not be listed");
            listing.unreadable.push(match folder {
                Some(folder) => UnreadableRecords::Folder {
                    path: folder.path,
                    includes_subfolders: folder.includes_subfolders,
                },
                None => UnreadableRecords::Anywhere,
            });
        }
        Ok(listing)
    }

    fn read_held(&self, path: &VaultPath) -> Result<Option<RecordText>, RecordStoreError> {
        let relative = path.portable_relative();
        let at = At {
            root: path.root_id(),
            path: &relative,
        };
        if let Some(base) = self.governing(at)?
            && matches!(
                self.with_database(at.root, &base, |_| Ok(())),
                Err(RecordIssue::ImportRequired { .. })
            )
        {
            return Ok(None);
        }
        self.read(path)
    }

    fn write(&self, request: &WriteMutation) -> Result<WriteOutcome, RecordStoreError> {
        let (base, relative) = self.claimed(&request.path)?;
        let root = request.path.root_id();
        let text = std::str::from_utf8(request.content.as_bytes())
            .map_err(|_| RecordIssue::Unrepresentable { path: relative.clone() })?;
        let CheckedRecord { record, note } = CheckedRecord::try_from(SubmittedNote {
            path: &relative,
            text,
            columns: &base.columns,
        })?;
        let current = self.stored(root, &base, &relative)?;
        let current_hash = current.as_ref().map(|(_, note)| note.content_hash.clone());
        if current_hash != request.expected_hash {
            return Err(RecordStoreError::Conflict {
                path: relative,
                current_hash,
            });
        }
        let outcome = WriteOutcome {
            path: request.path.clone(),
            bytes_written: note.text.len(),
            content_hash: note.content_hash.clone(),
            created: current.is_none(),
        };
        self.ready(root, &base)?;
        // The same text again changes nothing about the record.
        if current_hash.as_ref() != Some(&note.content_hash) {
            self.put(root, &base, &record, current.map(|(stored, _)| stored))?;
        }
        Ok(outcome)
    }

    fn delete(&self, request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError> {
        let (base, relative) = self.claimed(&request.path)?;
        self.changing(request.path.root_id(), &base, |records| {
            let missing = || RecordsError::NotFound {
                base: base.base.clone(),
                path: relative.clone(),
            };
            let records = records.ok_or_else(missing)?;
            let stored = records.get(&relative)?;
            if stored.record.path != relative {
                return Err(missing().into());
            }
            Ok(records.delete(&relative, &stored.record.content_hash)?)
        })?;
        Ok(DeleteOutcome {
            path: request.path.clone(),
            deleted: true,
            trashed: request.mode == DeleteMode::Trash,
        })
    }

    fn check_move(&self, request: &MoveMutation) -> Result<Option<(VaultPath, VaultPath)>, RecordStoreError> {
        self.companion_of(request)
    }

    fn check_delete(&self, request: &DeleteMutation) -> Result<(), RecordStoreError> {
        self.check_removal(request)
    }

    fn move_record(&self, request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError> {
        let (base, from) = self.claimed(&request.source)?;
        let to = request.destination.portable_relative();
        self.changing(request.source.root_id(), &base, |records| {
            let records = records.ok_or_else(|| RecordsError::NotFound {
                base: base.base.clone(),
                path: from.clone(),
            })?;
            Ok(records.move_record(&from, &to)?)
        })?;
        Ok(MoveOutcome {
            source: request.source.clone(),
            destination: request.destination.clone(),
            companion: None,
        })
    }

    fn delete_folder(&self, request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError> {
        if let Some((base, paths)) = self.below(&request.path)? {
            self.changing(request.path.root_id(), &base, |records| {
                Ok(records.map_or(Ok(()), |records| records.delete_paths(&paths))?)
            })?;
        }
        Ok(DeleteOutcome {
            path: request.path.clone(),
            deleted: true,
            trashed: request.mode == DeleteMode::Trash,
        })
    }

    fn move_folder(&self, request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError> {
        if let Some((base, _)) = self.below(&request.source)? {
            let from = request.source.portable_relative();
            let to = request.destination.portable_relative();
            self.changing(request.source.root_id(), &base, |records| {
                Ok(records.map_or(Ok(0), |records| records.move_folder(&from, &to))?)
            })?;
        }
        Ok(MoveOutcome {
            source: request.source.clone(),
            destination: request.destination.clone(),
            companion: None,
        })
    }
}

impl VaultRecords {
    fn put(
        &self,
        root: VaultRootId,
        base: &SqliteBase,
        record: &Record,
        current: Option<StoredRecord>,
    ) -> Result<(), RecordIssue> {
        let now = self.clock.now();
        self.with_database(root, base, |records| {
            let records = records.ok_or_else(|| RecordsError::Missing {
                base: base.base.clone(),
            })?;
            Ok(match current {
                None => records.insert(record, now),
                Some(stored) => records.update(record, &stored.record.content_hash, now),
            }?)
        })
    }
}

/// The same records, for the server's own readers (managed indexes, file names, events, and projection): a folder of
/// a base that cannot be served is read as holding no records rather than refusing their whole walk.
#[derive(Debug)]
pub(crate) struct DerivedReads(pub(crate) Arc<VaultRecords>);

impl RecordStore for DerivedReads {
    fn scope(&self, path: &VaultPath) -> Result<Option<RecordScope>, RecordStoreError> {
        self.0.scope(path)
    }

    fn custody(&self, path: &VaultPath) -> Result<NoteCustody, RecordStoreError> {
        self.0.custody(path)
    }

    fn read(&self, path: &VaultPath) -> Result<Option<RecordText>, RecordStoreError> {
        self.0.read(path)
    }

    fn list(&self, root: VaultRootId) -> Result<Vec<RecordEntry>, RecordStoreError> {
        self.0.list(root)
    }

    fn write(&self, request: &WriteMutation) -> Result<WriteOutcome, RecordStoreError> {
        self.0.write(request)
    }

    fn delete(&self, request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError> {
        self.0.delete(request)
    }

    fn move_record(&self, request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError> {
        self.0.move_record(request)
    }

    fn delete_folder(&self, request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError> {
        self.0.delete_folder(request)
    }

    fn move_folder(&self, request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError> {
        self.0.move_folder(request)
    }

    fn check_move(&self, request: &MoveMutation) -> Result<Option<(VaultPath, VaultPath)>, RecordStoreError> {
        self.0.check_move(request)
    }

    fn check_delete(&self, request: &DeleteMutation) -> Result<(), RecordStoreError> {
        self.0.check_delete(request)
    }
}
