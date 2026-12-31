//! Mutations where a record store is attached: which of them the store carries out, and which are refused because
//! records and files would end up somewhere neither has a meaning.
//!
//! Each entry point is reached only after the confinement and server-owned checks, and returns `None` when the
//! mutation is an ordinary one of files. A file at a record's path is a note generated from the record: it shares the
//! record's fate on a move or delete, so that nothing is left at a path the caller has emptied. The derived file is
//! always dealt with first and the store last, so a failure part way never costs the record. A store that writes the
//! notes itself says which files those are ([`NoteCustody`]): it removes them once their records are gone, so that
//! text written into one is kept first, and any other file at a record's path is left where it is. Deleting a whole
//! folder of records is ordered in `record_folder`.

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use contextos_core::{
    AppendMutation, AppendOutcome, ContentHash, CreateDirectoryMutation, CreateDirectoryOutcome, DeleteMode,
    DeleteMutation, DeleteOutcome, MoveMutation, MoveOutcome, NoteCustody, RecordStanding, RecordStore, RecordText,
    VaultPath, VaultPathInput, VaultRootId, WriteContent, WriteMutation, WriteOutcome,
};
use walkdir::WalkDir;

use crate::mutate::{trash_context, validate_expected_hash};
use crate::record_read::RecordFailure;
use crate::record_view::RecordsBelow;
use crate::{Filesystem, FsError};

/// What a move took with it, which is what has to go back if the store cannot take the move in.
pub(crate) struct Carried {
    pub(crate) outcome: MoveOutcome,
    /// Whether anything on disk moved.
    pub(crate) files: bool,
    pub(crate) records: MovedRecords,
}

/// The records a move moved in the store.
#[derive(Clone, Copy)]
pub(crate) enum MovedRecords {
    None,
    One,
    Folder,
}

impl Filesystem {
    pub(crate) fn delete_records(
        &self,
        store: &dyn RecordStore,
        request: &DeleteMutation,
        target: &Path,
    ) -> Result<Option<DeleteOutcome>, FsError> {
        let outcome = DeleteOutcome {
            path: request.path.clone(),
            deleted: true,
            trashed: request.mode == DeleteMode::Trash,
            warnings: Vec::new(),
        };
        let failed = |error| {
            FsError::from(RecordFailure {
                path: &request.path,
                error,
            })
        };
        store.check_delete(request).map_err(failed)?;
        if let Some(record) = store.read(&request.path).map_err(failed)? {
            let custody = store.custody(&request.path).map_err(failed)?;
            self.discard_record(&request.path, &record, request.mode, custody, target)?;
            store.delete(request).map_err(failed)?;
            return Ok(Some(outcome));
        }
        if !standing(store, &request.path)?.below {
            return Ok(None);
        }
        if request.mode != DeleteMode::HardRecursive {
            return Err(FsError::DirectoryNotEmpty {
                path: target.to_path_buf(),
            });
        }
        Ok(Some(DeleteOutcome {
            warnings: self.delete_record_folder(store, request, target)?,
            ..outcome
        }))
    }

    /// The files below the folder `path` that outlast its deletion here: the notes the store removes itself, and the
    /// files at its records' paths that it did not write.
    pub(crate) fn kept_below(
        &self,
        store: &dyn RecordStore,
        path: &VaultPath,
        folder: &Path,
    ) -> Result<HashSet<PathBuf>, FsError> {
        let records = self.records_below(path)?;
        let held: HashSet<PathBuf> = records.files().map(|(below, _)| PathBuf::from(below)).collect();
        let mut kept = HashSet::new();
        for below in files_below(folder) {
            let below = below?;
            let Ok(file) = self.path_below(path, &below) else {
                continue;
            };
            let custody = store
                .custody(&file)
                .map_err(|error| FsError::from(RecordFailure { path: &file, error }))?;
            if custody == NoteCustody::Generated || (custody == NoteCustody::Foreign && held.contains(&below)) {
                kept.insert(folder.join(below));
            }
        }
        Ok(kept)
    }

    /// Does what must be done before a record leaves the store: keeps a copy in the platform trash when the delete
    /// is recoverable, and disposes of the file at its path when that shares its fate.
    fn discard_record(
        &self,
        path: &VaultPath,
        record: &RecordText,
        mode: DeleteMode,
        custody: NoteCustody,
        target: &Path,
    ) -> Result<(), FsError> {
        let note = custody == NoteCustody::Follows && target.is_file();
        match mode {
            DeleteMode::Trash => {
                self.trash_copy(path, record.content.as_bytes())?;
                if note {
                    trash(target, target)?;
                }
            }
            DeleteMode::Hard | DeleteMode::HardRecursive if note => {
                fs::remove_file(target).map_err(|source| FsError::DeletePath {
                    path: target.to_path_buf(),
                    source,
                })?;
            }
            DeleteMode::Hard | DeleteMode::HardRecursive => {}
        }
        Ok(())
    }

    /// Sends a file holding `content`, named as the file at `path`, to the platform trash, leaving that file as it
    /// is. The copy is made inside the vault so that it reaches the same trash as the vault's files, rather than that
    /// of a temporary file system which may not outlive a restart.
    ///
    /// # Errors
    ///
    /// Returns a typed failure when the copy cannot be made or trashed.
    pub fn trash_copy(&self, path: &VaultPath, content: &[u8]) -> Result<(), FsError> {
        let target: &Path = path.into();
        let failed = |source| FsError::CreateTemporary {
            path: target.to_path_buf(),
            source,
        };
        let root = self.roots.root(path.root_id()).ok_or_else(|| FsError::OutsideRoot {
            path: target.to_path_buf(),
        })?;
        let name = target.file_name().ok_or_else(|| FsError::NotFile {
            path: target.to_path_buf(),
        })?;
        let holder = tempfile::Builder::new()
            .prefix(".contextos-trash-")
            .tempdir_in(root.path())
            .map_err(failed)?;
        let copy = holder.path().join(name);
        let mut file = fs::File::create(&copy).map_err(failed)?;
        file.write_all(content).and_then(|()| file.sync_all()).map_err(failed)?;
        drop(file);
        trash(&copy, target)
    }

    pub(crate) fn move_records(
        &self,
        store: &dyn RecordStore,
        request: &MoveMutation,
        source: &Path,
        destination: &Path,
    ) -> Result<Option<Carried>, FsError> {
        let outcome = MoveOutcome {
            source: request.source.clone(),
            destination: request.destination.clone(),
            companion: None,
        };
        let unsupported = || FsError::RecordMoveUnsupported {
            path: source.to_path_buf(),
        };
        let failed = |error| {
            FsError::from(RecordFailure {
                path: &request.source,
                error,
            })
        };
        if let Some(companion) = store.check_move(request).map_err(failed)? {
            self.move_pair(store, request, &companion, source, destination)?;
            return Ok(Some(Carried {
                outcome: MoveOutcome {
                    companion: Some(companion),
                    ..outcome
                },
                files: true,
                records: MovedRecords::None,
            }));
        }
        if store.entry(&request.source).map_err(failed)?.is_some() {
            if !same_store(store, &request.source, &request.destination)? {
                return Err(unsupported());
            }
            require_free(store, &request.destination, destination)?;
            let note = source.is_file() && store.custody(&request.source).map_err(failed)? != NoteCustody::Foreign;
            self.move_with_files(request, note, source, destination, || store.move_record(request))?;
            return Ok(Some(Carried {
                outcome,
                files: note,
                records: MovedRecords::One,
            }));
        }
        if source.is_file() {
            if scope_of(store, &request.destination)?.is_some() {
                return Err(unsupported());
            }
            require_free(store, &request.destination, destination)?;
            return Ok(None);
        }
        let records = self.records_below(&request.source)?;
        if records.is_empty() {
            if source.is_dir() {
                self.refuse_files_entering_a_store(store, request, source)?;
                require_free(store, &request.destination, destination)?;
            }
            return Ok(None);
        }
        if request.destination.relative().starts_with(request.source.relative())
            || !self.records_stay_in_their_stores(store, request, &records)?
        {
            return Err(unsupported());
        }
        let on_disk = source.is_dir();
        if on_disk {
            self.refuse_claimed_files(store, request, source, &records)?;
        }
        require_free(store, &request.destination, destination)?;
        self.move_with_files(request, on_disk, source, destination, || store.move_folder(request))?;
        Ok(Some(Carried {
            outcome,
            files: on_disk,
            records: MovedRecords::Folder,
        }))
    }

    /// Tells the store that a move is done, and moves back whatever went when it cannot take that in.
    pub(crate) fn take_move_in(
        store: &dyn RecordStore,
        request: &MoveMutation,
        carried: &Carried,
    ) -> Result<(), FsError> {
        let Err(error) = store.moved(request) else {
            return Ok(());
        };
        let back = MoveMutation {
            source: request.destination.clone(),
            destination: request.source.clone(),
            ..request.clone()
        };
        let source: &Path = (&request.source).into();
        let destination: &Path = (&request.destination).into();
        let mut left = None;
        if carried.files {
            // Records stay with files that cannot go back, so nothing more is moved.
            fs::rename(destination, source).map_err(|restore| FsError::LeftMoved {
                path: source.to_path_buf(),
                at: destination.to_path_buf(),
                cause: format!("{error}; {restore}"),
            })?;
            if let Some((from, to)) = &carried.outcome.companion {
                let (from, to): (&Path, &Path) = (from.into(), to.into());
                left = fs::rename(to, from).err().map(|restore| FsError::LeftMoved {
                    path: from.to_path_buf(),
                    at: to.to_path_buf(),
                    cause: format!("{error}; {restore}"),
                });
            }
        }
        let records = match carried.records {
            MovedRecords::None => Ok(()),
            MovedRecords::One => store.move_record(&back).map(|_| ()),
            MovedRecords::Folder => store.move_folder(&back).map(|_| ()),
        };
        if let Err(restore) = records {
            left = Some(FsError::RecordsLeftMoved {
                path: source.to_path_buf(),
                at: destination.to_path_buf(),
                cause: format!("{error}; {restore}"),
            });
        }
        if let Err(restore) = store.moved(&back) {
            tracing::warn!(code = %restore, "a record store could not take a move back in");
        }
        Err(left.unwrap_or_else(|| {
            FsError::from(RecordFailure {
                path: &request.source,
                error,
            })
        }))
    }

    /// Moves a file together with the companion a store names for it, both or neither. Both destinations are checked
    /// before either file moves.
    fn move_pair(
        &self,
        store: &dyn RecordStore,
        request: &MoveMutation,
        companion: &(VaultPath, VaultPath),
        source: &Path,
        destination: &Path,
    ) -> Result<(), FsError> {
        let (from, to) = companion;
        self.server_owned.check_subtree(from, &request.origin)?;
        self.server_owned.check_subtree(to, &request.origin)?;
        let (from_file, to_file) = (self.revalidate(from)?, self.revalidate(to)?);
        require_free(store, &request.destination, destination)?;
        require_free(store, to, &to_file)?;
        self.rename_path(&request.destination, source.to_path_buf(), destination.to_path_buf())?;
        if let Err(error) = self.rename_path(to, from_file, to_file) {
            if let Err(restore) = fs::rename(destination, source) {
                tracing::warn!(error = %restore, "a file could not be moved back after its companion could not be moved");
            }
            return Err(error);
        }
        Ok(())
    }

    /// Moves what is on disk, when there is anything, and then what is in the store, putting the files back if the
    /// store refuses.
    fn move_with_files(
        &self,
        request: &MoveMutation,
        on_disk: bool,
        source: &Path,
        destination: &Path,
        in_store: impl FnOnce() -> Result<MoveOutcome, contextos_core::RecordStoreError>,
    ) -> Result<(), FsError> {
        if on_disk {
            self.rename_path(&request.destination, source.to_path_buf(), destination.to_path_buf())?;
        }
        if let Err(error) = in_store() {
            if on_disk && let Err(restore) = fs::rename(destination, source) {
                tracing::warn!(error = %restore, "a generated note could not be moved back after a refused record move");
            }
            return Err(FsError::from(RecordFailure {
                path: &request.source,
                error,
            }));
        }
        Ok(())
    }

    /// Whether every record below the source would be held by the same store at its new path.
    fn records_stay_in_their_stores(
        &self,
        store: &dyn RecordStore,
        request: &MoveMutation,
        records: &RecordsBelow,
    ) -> Result<bool, FsError> {
        for (below, _) in records.files() {
            let from = self.path_below(&request.source, Path::new(below))?;
            let to = self.path_below(&request.destination, Path::new(below))?;
            if !same_store(store, &from, &to)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Refuses a folder move that would put a file at a path a store holds.
    fn refuse_files_entering_a_store(
        &self,
        store: &dyn RecordStore,
        request: &MoveMutation,
        source: &Path,
    ) -> Result<(), FsError> {
        for file in files_below(source) {
            if self.claimed(store, &request.destination, &file?)? {
                return Err(FsError::RecordMoveUnsupported {
                    path: source.to_path_buf(),
                });
            }
        }
        Ok(())
    }

    /// Refuses to move a folder of records holding a file, other than a record's own note, at a path a store holds
    /// before or after the move. Any other file, such as the folder's managed index, goes along with the records.
    fn refuse_claimed_files(
        &self,
        store: &dyn RecordStore,
        request: &MoveMutation,
        source: &Path,
        records: &RecordsBelow,
    ) -> Result<(), FsError> {
        let notes: HashSet<PathBuf> = records.files().map(|(path, _)| PathBuf::from(path)).collect();
        for file in files_below(source) {
            let file = file?;
            if !notes.contains(&file)
                && (self.claimed(store, &request.source, &file)? || self.claimed(store, &request.destination, &file)?)
            {
                return Err(FsError::RecordMoveUnsupported {
                    path: source.to_path_buf(),
                });
            }
        }
        Ok(())
    }

    /// Whether a store holds the path `below` the folder `folder`. A name that is no valid vault path cannot be a
    /// record's, so no store holds it.
    fn claimed(&self, store: &dyn RecordStore, folder: &VaultPath, below: &Path) -> Result<bool, FsError> {
        match self.path_below(folder, below) {
            Ok(path) => Ok(scope_of(store, &path)?.is_some()),
            Err(_) => Ok(false),
        }
    }

    /// The validated path `below` the folder `folder`.
    fn path_below(&self, folder: &VaultPath, below: &Path) -> Result<VaultPath, FsError> {
        let absolute: &Path = folder.into();
        let path: PathBuf = absolute.join(below);
        VaultPath::try_from(VaultPathInput {
            roots: &self.roots,
            raw: &path.to_string_lossy(),
        })
        .map_err(|source| FsError::PathValidation { path, source })
    }
}

pub(crate) fn write_record(
    store: &dyn RecordStore,
    request: &WriteMutation,
    target: &Path,
) -> Result<Option<WriteOutcome>, FsError> {
    store.check_write(request).map_err(|error| {
        FsError::from(RecordFailure {
            path: &request.path,
            error,
        })
    })?;
    refuse_file_over_records(store, &request.path, target)?;
    if scope_of(store, &request.path)?.is_none() {
        return Ok(None);
    }
    if matches!(request.content, WriteContent::Binary(_)) {
        return Err(FsError::RecordBinaryContent {
            path: target.to_path_buf(),
        });
    }
    let current = record_to_change(store, &request.path, target)?;
    let current_hash = current.map(|record| record.entry.content_hash);
    validate_expected_hash(
        target,
        current_hash
            .clone()
            .map(|hash| move || Ok::<ContentHash, FsError>(hash)),
        request,
    )?;
    // The store holds the record to what was just observed, whatever the caller supplied or forced.
    let observed = WriteMutation {
        expected_hash: current_hash,
        ..request.clone()
    };
    store.write(&observed).map(Some).map_err(|error| {
        FsError::from(RecordFailure {
            path: &request.path,
            error,
        })
    })
}

pub(crate) fn append_record(
    store: &dyn RecordStore,
    request: &AppendMutation,
    target: &Path,
) -> Result<Option<AppendOutcome>, FsError> {
    refuse_file_over_records(store, &request.path, target)?;
    if scope_of(store, &request.path)?.is_none() {
        return Ok(None);
    }
    let current = record_to_change(store, &request.path, target)?;
    let created = current.is_none();
    let (held, expected_hash) = current.map_or_else(
        || (String::new(), None),
        |record| (record.content, Some(record.entry.content_hash)),
    );
    let mut appended = String::new();
    if held.is_empty() {
        appended.push_str(&request.preamble);
    }
    appended.push_str(&request.content);
    store
        .write(&WriteMutation {
            path: request.path.clone(),
            content: (held + &appended).into(),
            expected_hash,
            force: false,
            origin: request.origin.clone(),
        })
        .map_err(|error| {
            FsError::from(RecordFailure {
                path: &request.path,
                error,
            })
        })?;
    Ok(Some(AppendOutcome {
        path: request.path.clone(),
        bytes_appended: appended.len(),
        created,
    }))
}

/// `Some` when the folder already exists for the records below it.
pub(crate) fn create_record_folder(
    store: &dyn RecordStore,
    request: &CreateDirectoryMutation,
    target: &Path,
) -> Result<Option<CreateDirectoryOutcome>, FsError> {
    let standing = standing(store, &request.path)?;
    if standing.at || standing.above {
        return Err(FsError::NotDirectory {
            path: target.to_path_buf(),
        });
    }
    Ok((standing.below && !target.exists()).then(|| CreateDirectoryOutcome {
        path: request.path.clone(),
        created: false,
    }))
}

fn scope_of(
    store: &dyn RecordStore,
    path: &VaultPath,
) -> Result<Option<(VaultRootId, contextos_core::RecordScope)>, FsError> {
    Ok(store
        .scope(path)
        .map_err(|error| FsError::from(RecordFailure { path, error }))?
        .map(|scope| (path.root_id(), scope)))
}

/// Whether one store holds both paths.
fn same_store(store: &dyn RecordStore, from: &VaultPath, to: &VaultPath) -> Result<bool, FsError> {
    let held = scope_of(store, from)?;
    Ok(held.is_some() && held == scope_of(store, to)?)
}

fn standing(store: &dyn RecordStore, path: &VaultPath) -> Result<RecordStanding, FsError> {
    store
        .standing(path)
        .map_err(|error| FsError::from(RecordFailure { path, error }))
}

/// Refuses to make a file or record where a record folder already is, or inside a record, as the file system refuses
/// the same for a directory and a file.
fn refuse_file_over_records(store: &dyn RecordStore, path: &VaultPath, target: &Path) -> Result<(), FsError> {
    let standing = standing(store, path)?;
    if standing.above {
        return Err(FsError::NotDirectory {
            path: target.to_path_buf(),
        });
    }
    if standing.below && !target.exists() {
        return Err(FsError::NotFile {
            path: target.to_path_buf(),
        });
    }
    Ok(())
}

/// The record a write or append at `path`, which a store holds, would change, or `None` when it would create one.
/// A file there with no record is something the store does not know about, so it is not silently hidden by one.
fn record_to_change(store: &dyn RecordStore, path: &VaultPath, target: &Path) -> Result<Option<RecordText>, FsError> {
    let current = store
        .read(path)
        .map_err(|error| FsError::from(RecordFailure { path, error }))?;
    if current.is_none() && target.is_dir() {
        return Err(FsError::NotFile {
            path: target.to_path_buf(),
        });
    }
    if current.is_none() && target.exists() {
        return Err(FsError::UnrecordedFile {
            path: target.to_path_buf(),
        });
    }
    Ok(current)
}

/// Refuses a move destination that anything occupies, on disk or in the store.
fn require_free(store: &dyn RecordStore, path: &VaultPath, target: &Path) -> Result<(), FsError> {
    let standing = standing(store, path)?;
    if standing.above {
        return Err(FsError::NotDirectory {
            path: target.to_path_buf(),
        });
    }
    if standing.at || standing.below || target.exists() {
        return Err(FsError::DestinationExists {
            path: target.to_path_buf(),
        });
    }
    Ok(())
}

/// Every entry below `folder` that is not a directory, by its path below it. Links are not followed.
fn files_below(folder: &Path) -> impl Iterator<Item = Result<PathBuf, FsError>> {
    WalkDir::new(folder)
        .follow_links(false)
        .into_iter()
        .filter_map(move |entry| {
            let entry = match entry {
                Ok(entry) if entry.file_type().is_dir() => return None,
                Ok(entry) => entry,
                Err(source) => {
                    return Some(Err(FsError::WalkDirectory {
                        path: folder.to_path_buf(),
                        source,
                    }));
                }
            };
            Some(
                entry
                    .path()
                    .strip_prefix(folder)
                    .map(Path::to_path_buf)
                    .map_err(|source| FsError::PrefixMismatch {
                        path: entry.path().to_path_buf(),
                        source,
                    }),
            )
        })
}

fn trash(path: &Path, named: &Path) -> Result<(), FsError> {
    trash_context().delete(path).map_err(|source| FsError::TrashPath {
        path: named.to_path_buf(),
        source,
    })
}
