//! Whether a vault's database can be read, found without changing it or anything beside it.
//!
//! The file is opened read-only. SQLite then plays back no journal and removes none, so a database left part-way
//! through a write is reported as that, and is neither finished nor taken for damage.

use std::path::Path;

use rusqlite::ErrorCode;

use crate::connection::{connect_to_look, is_no_database};
use crate::database::database_file;
use crate::layout::{LAYOUT, SHARED_TABLES};
use crate::register::summaries;
use crate::{BaseSummary, patience};

/// What the file of a vault's database is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DatabaseCondition {
    /// There is no file.
    Missing,
    /// It opens and passes SQLite's own check, and these are its bases.
    Sound(Vec<BaseSummary>),
    /// The file is not a database, or SQLite finds its pages malformed.
    Damaged,
    /// A journal beside it is still to be played back, which the next use of the database does.
    Interrupted,
    /// The file holds nothing at all, which SQLite reads as a database with no tables.
    Empty,
    /// Another process has it locked.
    Busy,
    /// It is a database laid out in a way this server does not know.
    Incompatible,
    /// It could not be read, for want of permission or some other failure that says nothing about its contents.
    Unreadable,
}

/// Returns what the database under `directory` is.
#[must_use]
pub fn inspect_database(directory: &Path) -> DatabaseCondition {
    let file = database_file(directory);
    match std::fs::metadata(&file) {
        Ok(metadata) if !metadata.is_file() => DatabaseCondition::Unreadable,
        Ok(metadata) if metadata.len() == 0 => DatabaseCondition::Empty,
        Ok(_) if is_no_database(&file) => DatabaseCondition::Damaged,
        // A refused permission is one of the failures SQLite reports only as being unable to open the file.
        Ok(_) => probe(&file).unwrap_or_else(|error| match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => DatabaseCondition::Busy,
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => DatabaseCondition::Damaged,
            Some(ErrorCode::ReadOnly) => DatabaseCondition::Interrupted,
            _ => DatabaseCondition::Unreadable,
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => DatabaseCondition::Missing,
        Err(_) => DatabaseCondition::Unreadable,
    }
}

fn probe(file: &Path) -> rusqlite::Result<DatabaseCondition> {
    let connection = connect_to_look(file)?;
    let layout: rusqlite::Result<i64> = connection.pragma_query_value(None, "user_version", |row| row.get(0));
    if patience::heard(file, layout)? != LAYOUT {
        return Ok(DatabaseCondition::Incompatible);
    }
    let checked: String = connection.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    if checked != "ok" {
        return Ok(DatabaseCondition::Damaged);
    }
    for table in SHARED_TABLES {
        if !connection.table_exists(None, table)? {
            return Ok(DatabaseCondition::Incompatible);
        }
    }
    Ok(DatabaseCondition::Sound(summaries(&connection)?))
}

#[cfg(test)]
#[path = "condition_test.rs"]
mod tests;
