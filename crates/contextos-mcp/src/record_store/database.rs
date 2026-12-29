//! The open database of each SQLite base, and what a missing one means.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use contextos_fs::FileVersion;
use contextos_records::{
    Access, DatabaseId, DatabaseRole, Owner, RecordColumns, RecordDatabase, RecordsError, SqliteRecords, database_file,
    database_summary_as,
};

use super::declaration::SqliteBase;
use super::error::{RecordIssue, Unfit};

#[derive(Debug)]
struct Open {
    version: FileVersion,
    columns: RecordColumns,
    /// The base that asked for the database.
    base: String,
    /// The base the database records as its owner.
    owner: String,
    records: SqliteRecords,
}

type Slot = Arc<Mutex<Option<Open>>>;

#[derive(Debug, Default)]
pub(super) struct Databases {
    slots: Mutex<BTreeMap<PathBuf, Slot>>,
}

/// A base's database, under the state directory of its vault.
#[derive(Clone, Copy)]
pub(super) struct DatabaseOf<'a> {
    pub(super) base: &'a SqliteBase,
    pub(super) state_directory: &'a Path,
    pub(super) access: Access,
    /// The database that is the base's, or `None` for a base that is new and has none yet.
    pub(super) id: Option<&'a DatabaseId>,
    /// Whether the base at a path still holds the database, which makes any other base asking for it a copy.
    pub(super) held_by: &'a dyn Fn(&str) -> bool,
    /// Whether the base's folder holds any note that would be one of its records.
    pub(super) has_notes: &'a dyn Fn() -> bool,
}

/// A database to open or create for a base.
pub(super) struct NewRecords<'a> {
    pub(super) base: &'a SqliteBase,
    pub(super) state_directory: &'a Path,
    pub(super) id: DatabaseId,
}

impl From<&SqliteBase> for Owner {
    fn from(base: &SqliteBase) -> Self {
        Self {
            base: base.base.clone(),
            folder: base.folder.path.clone(),
            includes_subfolders: base.folder.includes_subfolders,
        }
    }
}

impl From<NewRecords<'_>> for RecordDatabase {
    fn from(value: NewRecords<'_>) -> Self {
        Self {
            state_directory: value.state_directory.to_path_buf(),
            id: value.id,
            owner: Owner::from(value.base),
            columns: value.base.columns.clone(),
            role: DatabaseRole::Primary,
        }
    }
}

impl Databases {
    /// Runs `operation` on the base's primary database, or on `None` for a base that is new and has none yet. Nothing
    /// is created.
    ///
    /// # Errors
    ///
    /// Refuses a primary database that is missing though the sidecar names it, a database another base still holds,
    /// and a base whose database is not yet primary because its records are still its notes; otherwise the database's
    /// or the operation's failure.
    pub(super) fn with<T>(
        &self,
        of: DatabaseOf<'_>,
        operation: impl FnOnce(Option<&mut SqliteRecords>) -> Result<T, RecordIssue>,
    ) -> Result<T, RecordIssue> {
        let base = of.base.base.clone();
        let unpromoted = || RecordIssue::ImportIncomplete {
            base: base.clone(),
            unfit: Unfit::default(),
        };
        let Some(id) = of.id else {
            return if of.base.assigned || (of.has_notes)() {
                Err(unpromoted())
            } else {
                operation(None)
            };
        };
        let file = database_file(of.state_directory, id);
        // A connection held open can write, and one opened only to look is not kept.
        let slot = match of.access {
            Access::Change => Arc::clone(
                self.slots
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .entry(file.clone())
                    .or_default(),
            ),
            Access::Look => Arc::default(),
        };
        let mut open = slot.lock().unwrap_or_else(PoisonError::into_inner);
        // Inspected on every use, so a database removed or replaced is never read through a handle opened before.
        let version = match std::fs::metadata(&file) {
            Ok(metadata) => FileVersion::from(&metadata),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                *open = None;
                // A copy that is gone is built again from the notes; a primary is only ever restored.
                return Err(if of.base.marked_copy {
                    unpromoted()
                } else {
                    RecordsError::Missing { base }.into()
                });
            }
            Err(source) => return Err(RecordsError::Folder { base, source }.into()),
        };
        // Settled before the database is opened.
        let shared = |owner: &str| owner != base && (of.held_by)(owner);
        let refused = || RecordIssue::DatabaseShared { base: base.clone() };
        let current = open
            .take()
            .filter(|held| held.version == version && held.base == base && held.columns == of.base.columns);
        let mut held = match current {
            Some(held) if shared(&held.owner) => return Err(refused()),
            Some(held) => held,
            None => {
                let summary = database_summary_as(of.access, of.state_directory, id)?
                    .ok_or_else(|| RecordsError::Missing { base: base.clone() })?;
                let owner = summary.owner.base;
                if shared(&owner) {
                    return Err(refused());
                }
                // Asked before the database is opened, so only a primary is ever held open, and it stays one.
                if summary.role == DatabaseRole::Secondary {
                    return Err(unpromoted());
                }
                Open {
                    records: SqliteRecords::open_as(
                        of.access,
                        RecordDatabase::from(NewRecords {
                            base: of.base,
                            state_directory: of.state_directory,
                            id: id.clone(),
                        }),
                    )?,
                    version,
                    columns: of.base.columns.clone(),
                    base: base.clone(),
                    owner,
                }
            }
        };
        let result = held.records.patiently(
            |records| operation(Some(records)),
            |issue| matches!(issue, RecordIssue::Database(RecordsError::Busy { .. })),
        );
        *open = Some(held);
        result
    }
}
