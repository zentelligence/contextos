//! The open database of each SQLite base, and what a missing one means.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use contextos_fs::FileVersion;
use contextos_records::{
    DatabaseId, Owner, RecordColumns, RecordDatabase, RecordsError, SqliteRecords, database_file, database_summary,
};

use super::declaration::SqliteBase;
use super::error::RecordIssue;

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
    /// The database that is the base's, or `None` for a base that is new and has none yet.
    pub(super) id: Option<&'a DatabaseId>,
    /// Whether the base at a path still holds the database, which makes any other base asking for it a copy.
    pub(super) held_by: &'a dyn Fn(&str) -> bool,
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
        }
    }
}

impl Databases {
    /// Runs `operation` on the base's database, or on `None` for a base that is new and has none yet. Nothing is
    /// created.
    ///
    /// # Errors
    ///
    /// Refuses a database that is missing though the sidecar names it, one another base still holds, and a base whose
    /// earlier records are notes; otherwise the database's or the operation's failure.
    pub(super) fn with<T>(
        &self,
        of: DatabaseOf<'_>,
        operation: impl FnOnce(Option<&mut SqliteRecords>) -> Result<T, RecordIssue>,
    ) -> Result<T, RecordIssue> {
        let base = of.base.base.clone();
        let Some(id) = of.id else {
            return if of.base.assigned {
                Err(RecordIssue::ImportRequired { base })
            } else {
                operation(None)
            };
        };
        let file = database_file(of.state_directory, id);
        let slot = Arc::clone(
            self.slots
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(file.clone())
                .or_default(),
        );
        let mut open = slot.lock().unwrap_or_else(PoisonError::into_inner);
        // Inspected on every use, so a database removed or replaced is never read through a handle opened before.
        let version = match std::fs::metadata(&file) {
            Ok(metadata) => FileVersion::from(&metadata),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                *open = None;
                return Err(RecordsError::Missing { base }.into());
            }
            Err(source) => return Err(RecordsError::Folder { base, source }.into()),
        };
        // Settled before the database is opened, which may add columns to it.
        let shared = |owner: &str| owner != base && (of.held_by)(owner);
        let refused = || RecordIssue::DatabaseShared { base: base.clone() };
        let current = open
            .take()
            .filter(|held| held.version == version && held.base == base && held.columns == of.base.columns);
        let mut held = match current {
            Some(held) if shared(&held.owner) => return Err(refused()),
            Some(held) => held,
            None => {
                let owner = database_summary(of.state_directory, id)?
                    .ok_or_else(|| RecordsError::Missing { base: base.clone() })?
                    .owner
                    .base;
                if shared(&owner) {
                    return Err(refused());
                }
                Open {
                    records: SqliteRecords::open(RecordDatabase::from(NewRecords {
                        base: of.base,
                        state_directory: of.state_directory,
                        id: id.clone(),
                    }))?,
                    version,
                    columns: of.base.columns.clone(),
                    base: base.clone(),
                    owner,
                }
            }
        };
        let result = operation(Some(&mut held.records));
        *open = Some(held);
        result
    }
}
