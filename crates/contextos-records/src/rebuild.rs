//! Making a database anew where one is missing or damaged. It is built apart, under a name of its own, and takes the
//! live place only once it is whole, so that a rebuild stopped anywhere leaves every base refused as it was.
//!
//! Damage seldom spoils a whole file, so every base whose rows can all still be read is carried across as it was.
//! Nothing here reads notes: the caller adds the base it is rebuilding through [`Rebuild::database`].

use std::path::{Path, PathBuf};

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, ErrorCode, params, params_from_iter};
use serde_json::{Map, Value, json};
use time::OffsetDateTime;

use crate::columns::STANDARD_FIELDS;
use crate::connection::connect_immutable;
use crate::database::{build, database_file, writing};
use crate::layout::{LAYOUT, lay_out, records_table};
use crate::register::{Numbered, enter, rows};
use crate::replace::{BESIDE, suffixed, take_place};
use crate::values::quoted;
use crate::{
    Access, BaseId, BaseRole, DatabaseCondition, HostFiles, NewBase, PlacesFiles, RecordColumns, RecordsError,
    RegisteredBase, VaultDatabase, inspect_database,
};

/// What the database being built adds to the live one's name.
const STAGED: &str = ".rebuild";

/// One base of a damaged database, and whether its rows could all be read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SalvagedBase {
    pub base: RegisteredBase,
    /// Whether every one of its rows was read, and so it is carried across as it was.
    pub carried: bool,
}

/// What a damaged database still gives up.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Salvage {
    /// The register cannot be read, so not even the names of its bases are known and none is carried.
    RegisterUnreadable,
    /// Each base asked for, in path order.
    Bases(Vec<SalvagedBase>),
}

/// A database being built to take the live one's place.
#[derive(Debug)]
pub struct Rebuild {
    directory: PathBuf,
    database: VaultDatabase,
}

fn staged_file(directory: &Path) -> PathBuf {
    suffixed(&database_file(directory), STAGED)
}

/// Removes what an earlier rebuild, stopped before it took its place, left half built.
fn clear_staged(staged: &Path) -> Result<(), RecordsError> {
    let unfinished = suffixed(staged, ".new");
    for file in [staged.to_path_buf(), unfinished] {
        for suffix in std::iter::once("").chain(BESIDE) {
            match std::fs::remove_file(suffixed(&file, suffix)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(RecordsError::Folder { source: error });
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Why the live database is not one to put another in the place of, and otherwise whether it is damaged rather than
/// missing.
fn lost(directory: &Path) -> Result<bool, RecordsError> {
    match inspect_database(directory) {
        DatabaseCondition::Missing => Ok(false),
        DatabaseCondition::Damaged => Ok(true),
        DatabaseCondition::Busy => Err(RecordsError::Busy),
        DatabaseCondition::Interrupted => Err(RecordsError::Interrupted),
        DatabaseCondition::Empty | DatabaseCondition::Incompatible => Err(RecordsError::Incompatible),
        DatabaseCondition::Sound(_) | DatabaseCondition::Unreadable => Err(RecordsError::NotLost),
    }
}

impl Rebuild {
    /// Starts an empty database apart from the live one. The caller holds the vault's write lock.
    ///
    /// # Errors
    ///
    /// Refuses unless the live database is missing or damaged, and returns the failure to make the new one.
    pub fn begin(directory: &Path) -> Result<Self, RecordsError> {
        lost(directory)?;
        let staged = staged_file(directory);
        clear_staged(&staged)?;
        build(&staged, &HostFiles)?;
        Ok(Self {
            directory: directory.to_path_buf(),
            database: VaultDatabase::open_file(staged, Access::Change)?,
        })
    }

    /// The database being built, to add bases to.
    pub fn database(&mut self) -> &mut VaultDatabase {
        &mut self.database
    }

    /// Carries each base of the damaged database that `wanted` asks for across, when all its rows can be read: its
    /// records, revisions, counters, exports, columns, role, and id. The damaged file is only read. `wanted` leaves
    /// out any base already added to the new database, whether by its id or its path.
    ///
    /// # Errors
    ///
    /// Returns a failure to write the new database. A failure to read the damaged one is what [`Salvage`] tells.
    pub fn carry(&mut self, wanted: impl Fn(&RegisteredBase) -> bool) -> Result<Salvage, RecordsError> {
        if !lost(&self.directory)? {
            return Err(RecordsError::Missing);
        }
        salvage(&database_file(&self.directory), &self.database.connection, wanted)
    }

    /// Puts the new database in the live one's place, returning where everything that was there is now kept. The
    /// caller holds the vault's write lock.
    ///
    /// # Errors
    ///
    /// Refuses unless the new database is whole, holds the base `rebuilt` as its primary store, and the live one is
    /// still missing or damaged, and returns the failure of a step. Either way the live place holds what it held, or
    /// still nothing.
    pub fn install(
        self,
        files: &dyn PlacesFiles,
        rebuilt: &BaseId,
        at: OffsetDateTime,
    ) -> Result<Vec<PathBuf>, RecordsError> {
        let held = self
            .database
            .base_with_id(rebuilt)?
            .ok_or_else(|| RecordsError::BaseMissing {
                base_id: rebuilt.clone(),
            })?;
        if held.base.role != BaseRole::Primary {
            return Err(RecordsError::Incompatible);
        }
        self.database.close()?;
        let damaged = lost(&self.directory)?;
        take_place(
            files,
            &staged_file(&self.directory),
            &database_file(&self.directory),
            damaged,
            at,
        )
    }
}

/// Tells what [`Rebuild::carry`] would carry out of a damaged database, writing nothing anywhere on disk.
///
/// # Errors
///
/// Refuses unless the database is damaged, and returns a failure to try the copy.
pub fn survey_damaged(directory: &Path, wanted: impl Fn(&RegisteredBase) -> bool) -> Result<Salvage, RecordsError> {
    if !lost(directory)? {
        return Err(RecordsError::Missing);
    }
    // Copied into memory, so that the answer is the one the copy itself gives.
    let target = Connection::open_in_memory()?;
    lay_out(&target)?;
    salvage(&database_file(directory), &target, wanted)
}

fn salvage(
    damaged: &Path,
    target: &Connection,
    wanted: impl Fn(&RegisteredBase) -> bool,
) -> Result<Salvage, RecordsError> {
    // Read without its journals: none is waiting to be played back, and nothing beside it may change.
    let Ok(source) = connect_immutable(damaged) else {
        return Ok(Salvage::RegisterUnreadable);
    };
    let register = || -> rusqlite::Result<Option<Vec<Numbered>>> {
        let layout: i64 = source.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if layout != LAYOUT || !whole(&source, "bases")? {
            return Ok(None);
        }
        rows(&source).map(Some)
    };
    let Ok(Some(register)) = register() else {
        return Ok(Salvage::RegisterUnreadable);
    };
    let mut salvaged = Vec::new();
    for row in register.into_iter().filter(|row| wanted(&row.base)) {
        let carried = match carry_base(&source, target, &row) {
            Ok(()) => true,
            Err(Stopped::Unreadable) => false,
            Err(Stopped::Failed(error)) => return Err(error),
        };
        salvaged.push(SalvagedBase {
            base: row.base,
            carried,
        });
    }
    Ok(Salvage::Bases(salvaged))
}

/// Why a base was not carried.
enum Stopped {
    /// Its rows cannot all be read, or cannot all be held, so it is left out.
    Unreadable,
    /// The new database could not be written.
    Failed(RecordsError),
}

/// A failure to read the damaged database.
fn unread<T>(read: rusqlite::Result<T>) -> Result<T, Stopped> {
    read.map_err(|_| Stopped::Unreadable)
}

/// A failure to write the new database. Rows that break its rules are the damaged one's fault.
fn unwritten<T>(written: rusqlite::Result<T>) -> Result<T, Stopped> {
    written.map_err(|source| {
        if source.sqlite_error_code() == Some(ErrorCode::ConstraintViolation) {
            Stopped::Unreadable
        } else {
            Stopped::Failed(source.into())
        }
    })
}

/// Whether SQLite's own check finds nothing wrong with `table`, which is what makes a row missing from it known.
fn whole(source: &Connection, table: &str) -> rusqlite::Result<bool> {
    let checked: String = source.query_row(&format!("PRAGMA quick_check({table})"), [], |row| row.get(0))?;
    Ok(checked == "ok")
}

/// Copies one base, in one transaction of the new database, so that it is there whole or not at all.
fn carry_base(source: &Connection, target: &Connection, row: &Numbered) -> Result<(), Stopped> {
    let from = records_table(row.number);
    // A shared table that is not whole may have lost rows of any base, this one among them.
    for table in [from.as_str(), "columns", "counters", "exports"] {
        if !unread(whole(source, table))? {
            return Err(Stopped::Unreadable);
        }
    }
    let columns = held(source, row.number)?;
    let transaction = writing(target).map_err(Stopped::Failed)?;
    let number = enter(
        &transaction,
        NewBase {
            id: &row.base.id,
            location: &row.base.location,
            role: row.base.role,
            columns: &columns,
        },
    )
    .map_err(Stopped::Failed)?;
    unwritten(transaction.execute(
        "UPDATE bases SET revision = ? WHERE id = ?",
        params![row.base.revision, number],
    ))?;
    let names: Vec<String> = STANDARD_FIELDS
        .iter()
        .map(|(name, _)| quoted(name))
        .chain(columns.columns().iter().map(|column| quoted(column.name())))
        .chain(
            [
                "_path",
                "_body",
                "_content_hash",
                "_size",
                "_created",
                "_modified",
                "_revision",
            ]
            .map(str::to_owned),
        )
        .collect();
    let names = names.join(", ");
    copy_rows(
        source,
        &transaction,
        Rows {
            select: &format!("SELECT {names} FROM {from} NOT INDEXED"),
            insert: &format!("INSERT INTO {} ({names})", records_table(number)),
            of: None,
        },
    )?;
    for (table, names) in [
        ("counters", "prefix, last"),
        ("exports", "path, revision, hash, exported"),
    ] {
        copy_rows(
            source,
            &transaction,
            Rows {
                select: &format!("SELECT {names} FROM {table} WHERE base = {}", row.number),
                insert: &format!("INSERT INTO {table} (base, {names})"),
                of: Some(number),
            },
        )?;
    }
    unwritten(transaction.commit())
}

/// The columns the damaged database says a base's table has, checked as a template's are, since their names go into
/// SQL.
fn held(source: &Connection, number: i64) -> Result<RecordColumns, Stopped> {
    let read = || {
        source
            .prepare("SELECT name, type FROM columns WHERE base = ?")?
            .query_map(params![number], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<(String, String)>>>()
    };
    let declared: Map<String, Value> = unread(read())?
        .into_iter()
        .map(|(name, column_type)| (name, json!({"type": column_type})))
        .collect();
    let template = Map::from_iter([("columns".to_owned(), Value::Object(declared))]);
    RecordColumns::try_from(&template).map_err(|_| Stopped::Unreadable)
}

/// Rows to copy: what reads them, what stores them without its values, and the base number to store before them.
#[derive(Clone, Copy)]
struct Rows<'a> {
    select: &'a str,
    insert: &'a str,
    of: Option<i64>,
}

fn copy_rows(source: &Connection, target: &Connection, copied: Rows<'_>) -> Result<(), Stopped> {
    let mut reading = unread(source.prepare(copied.select))?;
    let width = reading.column_count();
    let slots = vec!["?"; width + usize::from(copied.of.is_some())].join(", ");
    let mut writing = unwritten(target.prepare(&format!("{} VALUES ({slots})", copied.insert)))?;
    let mut rows = unread(reading.query([]))?;
    while let Some(row) = unread(rows.next())? {
        let mut values: Vec<SqlValue> = copied.of.map(SqlValue::Integer).into_iter().collect();
        for index in 0..width {
            values.push(unread(row.get(index))?);
        }
        unwritten(writing.execute(params_from_iter(values)))?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "rebuild_test.rs"]
mod tests;
