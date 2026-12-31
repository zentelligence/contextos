//! An in-memory record store holding records under `memory/readings/` and `memory/other/`, and a vault to use it in.

// Each test target compiles this module and uses its own part of it.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use contextos_core::{
    Clock, ContentHash, DeleteMode, DeleteMutation, DeleteOutcome, FolderContents, HeldRecord, MoveMutation,
    MoveOutcome, NoteCustody, Origin, RecordContent, RecordEntry, RecordScope, RecordStanding, RecordStore,
    RecordStoreError, RecordText, VaultPath, VaultPathInput, VaultRoot, VaultRootId, VaultRootInput, VaultSet,
    WriteMutation, WriteOutcome,
};
use contextos_fs::{Filesystem, FilesystemConfig, FilesystemService, FilesystemServiceConfig, FsLimits};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use time::OffsetDateTime;
use time::macros::datetime;

pub type TestResult = Result<(), Box<dyn std::error::Error>>;

pub const CREATED: OffsetDateTime = datetime!(2026-01-02 03:04:05 UTC);
pub const MODIFIED: OffsetDateTime = datetime!(2026-02-03 04:05:06 UTC);
pub const MAX_READ: u64 = 64;

const SCOPES: [&str; 2] = ["memory/readings/", "memory/other/"];

#[derive(Debug, Default)]
struct State {
    records: BTreeMap<String, (String, i64)>,
    revision: i64,
    refuse_mutations: bool,
    refuse_folder_delete: bool,
    unusable: Option<String>,
    custody: BTreeMap<String, NoteCustody>,
    /// The file the store says must move along with whatever is moved.
    companion: Option<(VaultPath, VaultPath)>,
    calls: usize,
    /// How often a folder was asked about as a whole.
    folder_questions: usize,
    /// How often every record was asked for.
    lists: usize,
    /// How often one folder's listing was asked for.
    folder_listings: usize,
    /// Run as a folder's records are about to be removed.
    before_folder_delete: Option<Hook>,
    /// A folder without which the records cannot be told, as when what declares them lies in it.
    needs: Option<std::path::PathBuf>,
    /// How the store refuses to take in a move.
    refused_move: Option<RefusedMove>,
    /// Each move the store was told of, as its source and destination.
    moved: Vec<(String, String)>,
}

/// How a store refuses to take in a move, and what has happened by the time the files are to go back.
#[derive(Clone, Debug)]
pub enum RefusedMove {
    /// Nothing else has changed.
    Only,
    /// The records can no longer be changed either.
    RecordsStuck,
    /// Something has since been made at this place, so the files cannot go back.
    Occupied(std::path::PathBuf),
}

struct Hook(Box<dyn Fn() + Send>);

impl std::fmt::Debug for Hook {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Hook")
    }
}

#[derive(Debug, Default)]
pub struct MemoryRecords {
    state: Mutex<State>,
}

pub fn hash(text: &str) -> ContentHash {
    ContentHash::from(<[u8; 32]>::from(Sha256::digest(text.as_bytes())))
}

fn entry(path: &str, content: &str, revision: i64) -> RecordEntry {
    RecordEntry {
        path: path.to_owned(),
        size: u64::try_from(content.len()).unwrap_or(u64::MAX),
        created: CREATED,
        modified: MODIFIED,
        revision,
        content_hash: hash(content),
    }
}

fn refusal() -> RecordStoreError {
    RecordStoreError::Refused {
        code: "records/database-busy",
        message: "the record database is in use".to_owned(),
        remediation: "Retry once the other process has finished.".into(),
    }
}

impl MemoryRecords {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn seed(&self, path: &str, content: &str) {
        let mut state = self.state();
        state.revision += 1;
        let revision = state.revision;
        state.records.insert(path.to_owned(), (content.to_owned(), revision));
    }

    pub fn text(&self, path: &str) -> Option<String> {
        self.state().records.get(path).map(|(content, _)| content.clone())
    }

    pub fn paths(&self) -> Vec<String> {
        self.state().records.keys().cloned().collect()
    }

    pub fn refuse_mutations(&self) {
        self.state().refuse_mutations = true;
    }

    /// Makes the store refuse to remove a folder's records, once whatever was to happen before that has.
    pub fn refuse_folder_delete(&self) {
        self.state().refuse_folder_delete = true;
    }

    /// Makes the store refuse to list the folder `folder` (vault-relative).
    pub fn refuse_folder(&self, folder: &str) {
        self.state().unusable = Some(folder.to_owned());
    }

    /// Names `companion` as the file that must move with the next file moved.
    pub fn pair(&self, companion: (VaultPath, VaultPath)) {
        self.state().companion = Some(companion);
    }

    /// Says what becomes of the file at `path`.
    pub fn assign(&self, path: &str, custody: NoteCustody) {
        self.state().custody.insert(path.to_owned(), custody);
    }

    /// Makes the store refuse to take in the next move.
    pub fn refuse_moved(&self, how: RefusedMove) {
        self.state().refused_move = Some(how);
    }

    pub fn moves_told(&self) -> Vec<(String, String)> {
        self.state().moved.clone()
    }

    pub fn calls(&self) -> usize {
        self.state().calls
    }

    pub fn folder_questions(&self) -> usize {
        self.state().folder_questions
    }

    pub fn folder_listings(&self) -> usize {
        self.state().folder_listings
    }

    pub fn lists(&self) -> usize {
        self.state().lists
    }

    pub fn before_folder_delete(&self, hook: impl Fn() + Send + 'static) {
        self.state().before_folder_delete = Some(Hook(Box::new(hook)));
    }

    pub fn needs(&self, folder: std::path::PathBuf) {
        self.state().needs = Some(folder);
    }

    fn changing(&self) -> Result<MutexGuard<'_, State>, RecordStoreError> {
        let state = self.state();
        if state.refuse_mutations {
            Err(refusal())
        } else {
            Ok(state)
        }
    }
}

impl RecordStore for MemoryRecords {
    fn check_move(&self, _request: &MoveMutation) -> Result<Option<(VaultPath, VaultPath)>, RecordStoreError> {
        Ok(self.state().companion.clone())
    }

    fn custody(&self, path: &VaultPath) -> Result<NoteCustody, RecordStoreError> {
        let held = self.state().custody.get(&path.portable_relative()).copied();
        Ok(held.unwrap_or_default())
    }

    fn scope(&self, path: &VaultPath) -> Result<Option<RecordScope>, RecordStoreError> {
        self.state().calls += 1;
        let relative = path.portable_relative();
        Ok(SCOPES
            .iter()
            .find(|scope| {
                relative.starts_with(*scope)
                    && !relative.ends_with("/index.md")
                    && Path::new(&relative)
                        .extension()
                        .is_some_and(|extension| extension == "md")
            })
            .map(|scope| RecordScope::from((*scope).to_owned())))
    }

    fn read(&self, path: &VaultPath) -> Result<Option<RecordText>, RecordStoreError> {
        let relative = path.portable_relative();
        let mut state = self.state();
        state.calls += 1;
        Ok(state.records.get(&relative).map(|(content, revision)| RecordText {
            entry: entry(&relative, content, *revision),
            content: content.clone(),
        }))
    }

    /// Says as a store does of a folder no record is in or below a scope of.
    fn may_hold_files_in(&self, folder: &VaultPath) -> bool {
        let relative = folder.portable_relative();
        let mut state = self.state();
        state.folder_questions += 1;
        SCOPES
            .iter()
            .any(|scope| relative.starts_with(scope.trim_end_matches('/')))
            || state
                .records
                .keys()
                .any(|record| record.rsplit_once('/').map_or("", |(parent, _)| parent) == relative)
    }

    fn check_folder(&self, folder: &VaultPath) -> Result<(), RecordStoreError> {
        if self.state().unusable.as_deref() == Some(folder.portable_relative().as_str()) {
            return Err(refusal());
        }
        Ok(())
    }

    fn list_folder(&self, folder: &VaultPath) -> Result<Option<FolderContents>, RecordStoreError> {
        let relative = folder.portable_relative();
        let mut state = self.state();
        state.folder_listings += 1;
        if state.unusable.as_deref() == Some(relative.as_str()) {
            return Err(refusal());
        }
        let prefix = if relative.is_empty() {
            String::new()
        } else {
            format!("{relative}/")
        };
        let mut contents = FolderContents::default();
        for (path, (content, revision)) in &state.records {
            let Some(rest) = path.strip_prefix(&prefix) else {
                continue;
            };
            if let Some((name, _)) = rest.split_once('/') {
                contents.folders.insert(name.to_owned());
                continue;
            }
            let fields = serde_json::Map::from_iter([("title".to_owned(), content.trim().into())]);
            contents.records.push(HeldRecord {
                entry: entry(path, content, *revision),
                content: RecordContent::Fields {
                    fields,
                    body: String::new(),
                },
            });
        }
        Ok(Some(contents))
    }

    fn list(&self, _root: VaultRootId) -> Result<Vec<RecordEntry>, RecordStoreError> {
        let mut state = self.state();
        state.calls += 1;
        state.lists += 1;
        if state.needs.as_ref().is_some_and(|folder| !folder.is_dir()) {
            return Ok(Vec::new());
        }
        Ok(state
            .records
            .iter()
            .map(|(path, (content, revision))| entry(path, content, *revision))
            .collect())
    }

    /// Answers from the records it holds, as a store with an index over their paths does without listing them.
    fn standing(&self, path: &VaultPath) -> Result<RecordStanding, RecordStoreError> {
        let relative = path.portable_relative();
        let mut state = self.state();
        state.calls += 1;
        Ok(state
            .records
            .keys()
            .fold(RecordStanding::default(), |standing, record| {
                standing.including(record, &relative)
            }))
    }

    /// Stores the text with a trailing newline, as a store that writes records out afresh may change what it is given.
    fn write(&self, request: &WriteMutation) -> Result<WriteOutcome, RecordStoreError> {
        let relative = request.path.portable_relative();
        let mut state = self.changing()?;
        let current = state.records.get(&relative).map(|(content, _)| hash(content));
        if current != request.expected_hash {
            return Err(RecordStoreError::Conflict {
                path: relative,
                current_hash: current,
            });
        }
        let mut content = String::from_utf8_lossy(request.content.as_bytes()).into_owned();
        if !content.ends_with('\n') {
            content.push('\n');
        }
        state.revision += 1;
        let revision = state.revision;
        let content_hash = hash(&content);
        state.records.insert(relative, (content, revision));
        Ok(WriteOutcome {
            path: request.path.clone(),
            bytes_written: request.content.len(),
            content_hash,
            created: current.is_none(),
        })
    }

    fn delete(&self, request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError> {
        let relative = request.path.portable_relative();
        if self.changing()?.records.remove(&relative).is_none() {
            return Err(RecordStoreError::NotFound { path: relative });
        }
        Ok(DeleteOutcome {
            path: request.path.clone(),
            deleted: true,
            trashed: false,
            warnings: Vec::new(),
        })
    }

    fn move_record(&self, request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError> {
        let (from, to) = (
            request.source.portable_relative(),
            request.destination.portable_relative(),
        );
        let mut state = self.changing()?;
        if state.records.contains_key(&to) {
            return Err(RecordStoreError::AlreadyExists { path: to });
        }
        let Some(record) = state.records.remove(&from) else {
            return Err(RecordStoreError::NotFound { path: from });
        };
        state.records.insert(to, record);
        Ok(MoveOutcome {
            source: request.source.clone(),
            destination: request.destination.clone(),
            companion: None,
        })
    }

    fn delete_folder(&self, request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError> {
        let below = format!("{}/", request.path.portable_relative());
        let mut state = self.changing()?;
        if let Some(hook) = &state.before_folder_delete {
            (hook.0)();
        }
        if state.refuse_folder_delete {
            return Err(RecordStoreError::AlreadyExists {
                path: request.path.portable_relative(),
            });
        }
        if state.needs.as_ref().is_none_or(|folder| folder.is_dir()) {
            state.records.retain(|path, _| !path.starts_with(&below));
        }
        Ok(DeleteOutcome {
            path: request.path.clone(),
            deleted: true,
            trashed: false,
            warnings: Vec::new(),
        })
    }

    fn moved(&self, request: &MoveMutation) -> Result<(), RecordStoreError> {
        let mut state = self.state();
        state.moved.push((
            request.source.portable_relative(),
            request.destination.portable_relative(),
        ));
        match state.refused_move.take() {
            None => return Ok(()),
            Some(RefusedMove::Only) => {}
            Some(RefusedMove::RecordsStuck) => state.refuse_mutations = true,
            Some(RefusedMove::Occupied(place)) => {
                std::fs::create_dir_all(place.join("since")).map_err(|_| refusal())?;
            }
        }
        Err(refusal())
    }

    fn move_folder(&self, request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError> {
        let below = format!("{}/", request.source.portable_relative());
        let to = request.destination.portable_relative();
        let mut state = self.changing()?;
        let moved: Vec<String> = state
            .records
            .keys()
            .filter(|path| path.starts_with(&below))
            .cloned()
            .collect();
        for path in moved {
            if let Some(record) = state.records.remove(&path) {
                state.records.insert(format!("{to}/{}", &path[below.len()..]), record);
            }
        }
        Ok(MoveOutcome {
            source: request.source.clone(),
            destination: request.destination.clone(),
            companion: None,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> OffsetDateTime {
        datetime!(2026-07-18 10:11:12 +10:00)
    }
}

pub struct Vault {
    pub directory: TempDir,
    pub roots: VaultSet,
    pub records: Arc<MemoryRecords>,
    pub filesystem: Filesystem,
    pub service: FilesystemService<FixedClock>,
}

impl Vault {
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        Self::within(tempfile::tempdir()?, Vec::new())
    }

    pub fn within(directory: TempDir, hidden: Vec<String>) -> Result<Self, Box<dyn std::error::Error>> {
        let roots = VaultSet::try_from(vec![VaultRoot::try_from(VaultRootInput {
            path: directory.path().to_path_buf(),
            managed: true,
            name: Some("vault".to_owned()),
        })?])?;
        let records = Arc::new(MemoryRecords::default());
        let filesystem = Filesystem::try_from(FilesystemConfig {
            roots: roots.clone(),
            limits: vec![FsLimits {
                max_read_bytes: MAX_READ,
                max_batch_files: 50,
            }],
            hidden: vec![hidden],
            atomic_write_guard: None,
        })?
        .with_record_store(Arc::clone(&records) as Arc<dyn RecordStore>);
        let service = FilesystemService::from(FilesystemServiceConfig {
            filesystem: filesystem.clone(),
            clock: FixedClock,
        });
        Ok(Self {
            directory,
            roots,
            records,
            filesystem,
            service,
        })
    }

    pub fn path(&self, raw: &str) -> Result<VaultPath, Box<dyn std::error::Error>> {
        Ok(VaultPath::try_from(VaultPathInput {
            roots: &self.roots,
            raw,
        })?)
    }

    pub fn file(&self, relative: &str, content: &str) -> TestResult {
        let target = self.directory.path().join(relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(target, content)?;
        Ok(())
    }

    pub fn disk(&self, relative: &str) -> std::path::PathBuf {
        self.directory.path().join(Path::new(relative))
    }

    pub fn write(
        &self,
        raw: &str,
        content: &str,
        expected: Option<ContentHash>,
    ) -> Result<WriteOutcome, contextos_fs::FsError> {
        let path = VaultPath::try_from(VaultPathInput {
            roots: &self.roots,
            raw,
        })
        .map_err(|source| contextos_fs::FsError::PathValidation {
            path: raw.into(),
            source,
        })?;
        Ok(self
            .service
            .write_file(&WriteMutation {
                path,
                content: content.to_owned().into(),
                expected_hash: expected,
                force: false,
                origin: tool(),
            })?
            .value)
    }

    pub fn delete(&self, raw: &str, mode: DeleteMode) -> Result<DeleteOutcome, Box<dyn std::error::Error>> {
        Ok(self
            .service
            .delete_path(&DeleteMutation {
                path: self.path(raw)?,
                mode,
                origin: tool(),
            })?
            .value)
    }

    pub fn rename(&self, from: &str, to: &str) -> Result<MoveOutcome, Box<dyn std::error::Error>> {
        Ok(self
            .service
            .move_file(&MoveMutation {
                source: self.path(from)?,
                destination: self.path(to)?,
                origin: tool(),
            })?
            .value)
    }
}

pub fn tool() -> Origin {
    Origin::Tool("test".to_owned())
}

/// The stable code of a filesystem failure.
pub fn code<T>(result: Result<T, Box<dyn std::error::Error>>) -> Option<&'static str> {
    result.err().and_then(|error| {
        error
            .downcast_ref::<contextos_fs::FsError>()
            .map(contextos_fs::FsError::code)
    })
}

/// `path` as a message shows it: the folder it really is, since a temporary folder can be reached through a link or a
/// shortened Windows name, without the prefix Windows gives a resolved path.
pub fn shown(path: &Path) -> std::io::Result<String> {
    let resolved = path.canonicalize()?.display().to_string();
    Ok(resolved.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(resolved))
}
