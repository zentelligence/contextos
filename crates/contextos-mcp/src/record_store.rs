//! Records held in SQLite, served at vault paths: the adapter that joins each vault's SQLite bases to the filesystem's
//! record port.
//!
//! A base's sidecar says whether it keeps its records in SQLite; the folder its filters name says which paths are its
//! records: every `.md` path there except each folder's `index.md`, any base's sidecar, and the paths of a base of a
//! narrower folder. A record reads as the note text rendered from its stored fields.
//!
//! A base of notes may keep a copy of them in SQLite, which changes nothing about how the base is served. SQLite
//! becomes its primary store only once the database holds every note.
//!
//! Each vault has one database, kept apart from everything that can be built again, with a register of its bases. A
//! base has a permanent id there, which its sidecar holds, so renaming the two files changes nothing but the path the
//! register records, at the next write.

mod base_files;
mod carried;
mod catalogue;
mod claims;
mod copy;
mod database;
mod declaration;
mod discovery;
mod error;
mod folder;
mod follow;
mod guard;
mod health;
mod identity;
mod note;
mod notes;
mod ownership;
mod promotion;
mod recovery;
mod router;
mod scan;

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};

use contextos_core::{
    Clock, DeleteMode, DeleteMutation, DeleteOutcome, FolderContents, FolderQuery, FolderRecords, LeftOut,
    MoveMutation, MoveOutcome, NoteCustody, Origin, RecordEntry, RecordListing, RecordScope, RecordStanding,
    RecordStore, RecordStoreError, RecordText, UnreadableRecords, VaultPath, VaultRootId, VaultSet, WriteMutation,
    WriteOutcome, WritesVault,
};
use contextos_fs::{Filesystem, FsError};
use contextos_records::{Access, Record, RecordsError, StoredRecord};

use self::catalogue::{Catalogue, Concern, Sources};
use self::claims::deepest;
use self::database::Database;
use self::declaration::{Declaration, DeclaringVault, HeldId, SqliteBase};
pub(crate) use self::error::{RecordIssue, Unfit};
use self::folder::Holder;
pub(crate) use self::health::{DatabaseFinding, DatabaseReport, Loss, Lost};
use self::note::{CheckedRecord, RecordFields, RenderedNote, SubmittedNote};
use self::ownership::{Register, Unusable};
pub(crate) use self::recovery::{Others, RebuildRefusal, Rebuilt};
pub(crate) use self::router::NoteRouter;
use crate::server::VaultClock;

/// What the record store is built from.
pub(crate) struct VaultRecordsConfig {
    pub(crate) roots: VaultSet,
    /// The plain files of every vault, with no record store attached.
    pub(crate) files: Filesystem,
    /// Where each vault keeps its derived state and its database, in configuration order.
    pub(crate) directories: Vec<VaultDirectories>,
    pub(crate) clock: VaultClock,
}

/// Where one vault keeps what the record store needs.
#[derive(Clone, Debug, Default)]
pub(crate) struct VaultDirectories {
    pub(crate) state: PathBuf,
    /// `None` when the default folder of the database cannot be used.
    pub(crate) sqlite: Option<PathBuf>,
}

#[derive(Debug)]
struct Vault {
    state_directory: PathBuf,
    database: Database,
    catalogue: Mutex<Catalogue>,
}

/// The records of every vault's SQLite bases.
#[derive(Debug)]
pub(crate) struct VaultRecords {
    roots: VaultSet,
    files: Filesystem,
    clock: VaultClock,
    vaults: Vec<Vault>,
    unreported: Mutex<notes::Unreported>,
    /// The notes last found unfit for the copy of each base, so that each is reported once unless a change names it.
    reported: Mutex<Reported>,
    /// The write pipeline, which the sidecar stamp goes through. Weak, since the pipeline reads through this store.
    writer: OnceLock<Weak<dyn WritesVault<Error = FsError>>>,
}

/// By vault and base, the path and reason of each note that could not be copied.
type Reported = HashMap<(VaultRootId, String), BTreeSet<(String, String)>>;

/// A vault-relative path with its vault.
#[derive(Clone, Copy)]
struct At<'a> {
    root: VaultRootId,
    path: &'a str,
}

/// The one SQLite base a path or folder belongs to.
type Governing = Option<Arc<SqliteBase>>;

impl From<VaultRecordsConfig> for VaultRecords {
    fn from(value: VaultRecordsConfig) -> Self {
        Self {
            roots: value.roots,
            files: value.files,
            clock: value.clock,
            vaults: value
                .directories
                .into_iter()
                .map(|directories| Vault {
                    state_directory: directories.state,
                    database: Database::from(directories.sqlite),
                    catalogue: Mutex::default(),
                })
                .collect(),
            unreported: Mutex::default(),
            reported: Mutex::default(),
            writer: OnceLock::new(),
        }
    }
}

impl VaultRecords {
    /// Gives the store the write pipeline, once it has been composed over the store.
    pub(crate) fn write_through<W>(&self, writer: &Arc<W>)
    where
        W: WritesVault<Error = FsError> + 'static,
    {
        // Set once, as the server is composed.
        let writer: Weak<W> = Arc::downgrade(writer);
        let _ = self.writer.set(writer);
    }

    /// Refuses a base whose declaration cannot be served, whatever paths it holds.
    ///
    /// # Errors
    ///
    /// Returns why the base cannot be used.
    pub(crate) fn check_base(&self, base: &VaultPath) -> Result<(), RecordStoreError> {
        let relative = base.portable_relative();
        let root = base.root_id();
        self.catalogue(root)?.1.watch(&relative);
        let declared = self
            .refreshed(root, Concern::Path(&relative))?
            .1
            .declared(&relative)
            .map(|declared| declared.declaration.clone());
        match declared {
            None | Some(Declaration::Notes | Declaration::Copied(_)) => Ok(()),
            Some(Declaration::Unusable(issue)) => Err(issue.as_ref().into()),
            Some(Declaration::Sqlite(sqlite)) => match self.with_database(root, &sqlite, |_| Ok(())) {
                // Its notes can all be taken, so reading them as they are is reading the records.
                Err(RecordIssue::ImportIncomplete { .. }) => Ok(self.assess(root, &sqlite)?),
                checked => Ok(checked?),
            },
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
            .declared(&relative)
            .is_some_and(|declared| matches!(declared.declaration, Declaration::Sqlite(_))))
    }

    /// The highest key number the base's database has stored under `prefix`, or 0 for a new base.
    ///
    /// # Errors
    ///
    /// Returns why the database cannot be used.
    pub(crate) fn last_key(&self, base: &VaultPath, prefix: &str) -> Result<u64, RecordStoreError> {
        let relative = base.portable_relative();
        let sqlite = self
            .catalogue(base.root_id())?
            .1
            .declared(&relative)
            .and_then(|declared| match &declared.declaration {
                Declaration::Sqlite(sqlite) => Some(Arc::clone(sqlite)),
                Declaration::Notes | Declaration::Copied(_) | Declaration::Unusable(_) => None,
            });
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
        for vault in &self.vaults {
            *vault.catalogue.lock().unwrap_or_else(PoisonError::into_inner) = Catalogue::default();
        }
    }

    fn vault(&self, root: VaultRootId) -> Option<(DeclaringVault<'_>, &Vault)> {
        let index = usize::try_from(root).ok()?;
        let vault = self.vaults.get(index)?;
        Some((
            DeclaringVault {
                files: &self.files,
                roots: &self.roots,
                root: self.roots.root(root)?,
            },
            vault,
        ))
    }

    /// The vault's database, for a question about the base at `base`.
    fn database(&self, root: VaultRootId, base: &str) -> Result<&Database, RecordIssue> {
        let (_, vault) = self
            .vault(root)
            .ok_or_else(|| RecordIssue::UnreadableDeclaration { base: base.to_owned() })?;
        if vault.database.directory().is_none() {
            return Err(Unusable::InState.refusing(base));
        }
        Ok(&vault.database)
    }

    fn catalogue(&self, root: VaultRootId) -> Result<(DeclaringVault<'_>, MutexGuard<'_, Catalogue>), RecordIssue> {
        let (declaring, vault) = self.vault(root).ok_or_else(|| RecordIssue::UnreadableDeclaration {
            base: "a vault that is not configured".to_owned(),
        })?;
        Ok((
            declaring,
            vault.catalogue.lock().unwrap_or_else(PoisonError::into_inner),
        ))
    }

    /// The catalogue brought up to date for a question, with the register it was judged against.
    fn judged(
        &self,
        root: VaultRootId,
        concern: Concern<'_>,
    ) -> Result<(Register, MutexGuard<'_, Catalogue>), RecordIssue> {
        let (declaring, vault) = self.vault(root).ok_or_else(|| RecordIssue::UnreadableDeclaration {
            base: "a vault that is not configured".to_owned(),
        })?;
        let mut catalogue = vault.catalogue.lock().unwrap_or_else(PoisonError::into_inner);
        let register = catalogue.refresh(
            Sources {
                vault: declaring,
                database: &vault.database,
                access: access(),
            },
            concern,
        );
        Ok((register, catalogue))
    }

    fn refreshed(
        &self,
        root: VaultRootId,
        concern: Concern<'_>,
    ) -> Result<(DeclaringVault<'_>, MutexGuard<'_, Catalogue>), RecordIssue> {
        let (_, catalogue) = self.judged(root, concern)?;
        let (declaring, _) = self.vault(root).ok_or_else(|| RecordIssue::UnreadableDeclaration {
            base: "a vault that is not configured".to_owned(),
        })?;
        Ok((declaring, catalogue))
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
        let (vault, catalogue) = self.refreshed(at.root, Concern::Path(at.path))?;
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
        });
        // A base not yet promoted holds its records in its notes, which the caller reads as the files they are.
        let stored = match stored {
            Err(RecordIssue::ImportIncomplete { .. }) => return Ok(None),
            stored => stored?,
        };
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
}

thread_local! {
    /// Set while this thread assesses the vaults, which must leave every database as it found it.
    static LOOKING: Cell<bool> = const { Cell::new(false) };
}

/// Runs `operation` with every record database this thread opens held read-only: nothing a process that died left
/// unfinished is played back, so that it can still be reported. It covers the server's own record stores too, which
/// the link check reads through.
pub(crate) fn only_looking<T>(operation: impl FnOnce() -> T) -> T {
    /// Restores on the way out, however that is, since the thread goes on to serve other requests.
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            LOOKING.set(self.0);
        }
    }
    let _restore = Restore(LOOKING.replace(true));
    operation()
}

fn access() -> Access {
    if LOOKING.get() { Access::Look } else { Access::Change }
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
        // Asked only of a change, under the vault's write lock.
        self.settle(at.root, &base)?;
        Ok(Some(RecordScope::from(base.base.clone())))
    }

    fn custody(&self, path: &VaultPath) -> Result<NoteCustody, RecordStoreError> {
        self.note_custody(path)
    }

    fn check_write(&self, request: &WriteMutation) -> Result<(), RecordStoreError> {
        // The server's own stamp takes nothing from a sidecar that a person would need.
        if matches!(&request.origin, Origin::Internal(origin) if origin.as_str() == identity::SIDECAR_STAMP) {
            return Ok(());
        }
        Ok(self.guard_sidecar(request)?)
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

    fn may_hold_files_in(&self, folder: &VaultPath) -> bool {
        self.any_claim_in(folder)
    }

    fn read_folder(&self, query: &FolderQuery<'_>) -> Result<FolderRecords, RecordStoreError> {
        Ok(self.records_of_folder(query, Holder::Refuses)?)
    }

    fn list_folder(&self, folder: &VaultPath) -> Result<Option<FolderContents>, RecordStoreError> {
        Ok(Some(self.listing_of_folder(folder)?))
    }

    fn check_folder(&self, folder: &VaultPath) -> Result<(), RecordStoreError> {
        let relative = folder.portable_relative();
        let root = folder.root_id();
        let holder = {
            let (_, catalogue) = self.refreshed(root, Concern::Path(&relative))?;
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

    fn standing(&self, path: &VaultPath) -> Result<RecordStanding, RecordStoreError> {
        Ok(self.standing_at(path.root_id(), &path.portable_relative())?)
    }

    fn listing(&self, root: VaultRootId) -> Result<RecordListing, RecordStoreError> {
        let declared = self.declared_bases(root)?;
        let mut listing = RecordListing::default();
        for (path, folder, declaration) in declared {
            // One base that cannot be read leaves the rest of the vault listed; its own folder refuses.
            let issue = match declaration {
                Ok(base) => match self.entries_of(root, &base) {
                    Ok(found) => {
                        listing.records.extend(found);
                        continue;
                    }
                    Err(issue) => issue,
                },
                Err(issue) => RecordIssue::Held(issue),
            };
            tracing::warn!(code = issue.code(), "the records of a base could not be listed");
            // A base with no folder to tell by and never given an id has no records to be missed.
            let may_hold = folder.is_some()
                || self
                    .catalogue(root)?
                    .1
                    .stated(&path)
                    .is_some_and(|stated| stated.id != HeldId::Absent);
            let area = folder.map_or(UnreadableRecords::Anywhere, UnreadableRecords::from);
            if may_hold {
                listing.left_out.push(LeftOut {
                    base: path,
                    area: area.clone(),
                    error: RecordStoreError::from(&issue),
                });
            }
            listing.unreadable.push(area);
        }
        Ok(listing)
    }

    fn write(&self, request: &WriteMutation) -> Result<WriteOutcome, RecordStoreError> {
        let (base, relative) = self.claimed(&request.path)?;
        let root = request.path.root_id();
        let base = self.settle(root, &base)?;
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
        let base = self.ready(root, &base)?;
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
            warnings: Vec::new(),
        })
    }

    fn check_move(&self, request: &MoveMutation) -> Result<Option<(VaultPath, VaultPath)>, RecordStoreError> {
        self.settle_around(&request.source)?;
        self.settle_around(&request.destination)?;
        self.companion_of(request)
    }

    fn moved(&self, request: &MoveMutation) -> Result<(), RecordStoreError> {
        self.follow_move(request)
    }

    fn check_delete(&self, request: &DeleteMutation) -> Result<(), RecordStoreError> {
        let on_disk: &Path = (&request.path).into();
        // Only a recursive delete takes a folder's files with it; any other is refused for a folder holding any.
        if request.mode == DeleteMode::HardRecursive || !on_disk.is_dir() {
            self.settle_around(&request.path)?;
        }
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
            warnings: Vec::new(),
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
            let records = records.ok_or(RecordsError::Missing)?;
            Ok(match current {
                None => records.insert(record, now),
                Some(stored) => records.update(record, &stored.record.content_hash, now),
            }?)
        })
    }
}

/// The same records, for the server's own readers (managed indexes, file names, events, projection, and the doctor):
/// a folder of a base that cannot be served does not refuse their whole walk. A reader of its listing or of its records
/// is told that they are missing, so that it never takes them for gone.
#[derive(Debug)]
pub(crate) struct DerivedReads {
    pub(crate) records: Arc<VaultRecords>,
    /// Whether a file whose record is refused is read as it is on disk, for a check of the files a person can correct.
    pub(crate) files_where_refused: bool,
}

impl RecordStore for DerivedReads {
    fn scope(&self, path: &VaultPath) -> Result<Option<RecordScope>, RecordStoreError> {
        self.records.scope(path)
    }

    fn custody(&self, path: &VaultPath) -> Result<NoteCustody, RecordStoreError> {
        self.records.custody(path)
    }

    fn read(&self, path: &VaultPath) -> Result<Option<RecordText>, RecordStoreError> {
        match self.records.read(path) {
            Err(_) if self.files_where_refused => Ok(None),
            read => read,
        }
    }

    /// A refused base claims its folder, so this holds whether or not refused records are read as their files.
    fn may_hold_files_in(&self, folder: &VaultPath) -> bool {
        self.records.may_hold_files_in(folder)
    }

    /// To a reader of files, a base that refuses the folder is only one left out, whose files are read as they are.
    fn read_folder(&self, query: &FolderQuery<'_>) -> Result<FolderRecords, RecordStoreError> {
        let holder = if self.files_where_refused {
            Holder::LeftOut
        } else {
            Holder::Refuses
        };
        Ok(self.records.records_of_folder(query, holder)?)
    }

    /// A folder refused here lists what is on disk and says why that may not be all, so that nothing takes its
    /// records for gone.
    fn list_folder(&self, folder: &VaultPath) -> Result<Option<FolderContents>, RecordStoreError> {
        self.records.list_folder(folder).or_else(|error| {
            Ok(Some(FolderContents {
                unread: Some(error),
                ..FolderContents::default()
            }))
        })
    }

    fn list(&self, root: VaultRootId) -> Result<Vec<RecordEntry>, RecordStoreError> {
        self.records.list(root)
    }

    fn check_write(&self, request: &WriteMutation) -> Result<(), RecordStoreError> {
        self.records.check_write(request)
    }

    fn standing(&self, path: &VaultPath) -> Result<RecordStanding, RecordStoreError> {
        self.records.standing(path)
    }

    fn write(&self, request: &WriteMutation) -> Result<WriteOutcome, RecordStoreError> {
        self.records.write(request)
    }

    fn delete(&self, request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError> {
        self.records.delete(request)
    }

    fn move_record(&self, request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError> {
        self.records.move_record(request)
    }

    fn delete_folder(&self, request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError> {
        self.records.delete_folder(request)
    }

    fn move_folder(&self, request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError> {
        self.records.move_folder(request)
    }

    fn check_move(&self, request: &MoveMutation) -> Result<Option<(VaultPath, VaultPath)>, RecordStoreError> {
        self.records.check_move(request)
    }

    fn moved(&self, request: &MoveMutation) -> Result<(), RecordStoreError> {
        self.records.moved(request)
    }

    fn check_delete(&self, request: &DeleteMutation) -> Result<(), RecordStoreError> {
        self.records.check_delete(request)
    }
}

#[cfg(test)]
#[path = "record_store_test.rs"]
mod tests;
