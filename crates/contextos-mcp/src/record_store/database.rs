//! The open database of each SQLite base, and what a missing one means.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use contextos_fs::FileVersion;
use contextos_records::{RecordColumns, RecordDatabase, RecordsError, SqliteRecords, database_file};

use super::declaration::SqliteBase;
use super::error::RecordIssue;

#[derive(Debug)]
struct Open {
    version: FileVersion,
    columns: RecordColumns,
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
}

impl From<DatabaseOf<'_>> for RecordDatabase {
    fn from(value: DatabaseOf<'_>) -> Self {
        Self {
            state_directory: value.state_directory.to_path_buf(),
            base: value.base.base.clone(),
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
    /// Refuses a database that is missing though the sidecar says one was created, and a base whose earlier records
    /// are notes; otherwise the database's or the operation's failure.
    pub(super) fn with<T>(
        &self,
        of: DatabaseOf<'_>,
        operation: impl FnOnce(Option<&mut SqliteRecords>) -> Result<T, RecordIssue>,
    ) -> Result<T, RecordIssue> {
        let base = of.base.base.clone();
        let file = database_file(of.state_directory, &base);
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
                return if of.base.stamped {
                    Err(RecordsError::Missing { base }.into())
                } else if of.base.assigned {
                    Err(RecordIssue::ImportRequired { base })
                } else {
                    operation(None)
                };
            }
            Err(source) => return Err(RecordsError::Folder { base, source }.into()),
        };
        let current = open
            .take()
            .filter(|held| held.version == version && held.columns == of.base.columns);
        let mut held = match current {
            Some(held) => held,
            None => Open {
                records: SqliteRecords::open(RecordDatabase::from(of))?,
                version,
                columns: of.base.columns.clone(),
            },
        };
        let result = operation(Some(&mut held.records));
        *open = Some(held);
        result
    }

    /// Creates the database of a new base that has none, leaving an existing one as it is. The caller holds the
    /// vault's write lock.
    pub(super) fn create_if_new(&self, of: DatabaseOf<'_>) -> Result<(), RecordIssue> {
        let new = self.with(of, |records| Ok(records.is_none()))?;
        if new {
            SqliteRecords::create(RecordDatabase::from(of))?;
        }
        Ok(())
    }
}
