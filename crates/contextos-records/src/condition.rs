//! Whether a record database can be read, found without changing it or anything beside it.
//!
//! The file is opened read-only. SQLite then plays back no journal and removes none, so a database left part-way
//! through a write is reported as that, and is neither finished nor taken for damage.

use std::io::Read as _;
use std::path::Path;

use rusqlite::{Connection, ErrorCode, OpenFlags};

use crate::identity::{database_file, read_summary};
use crate::store::{BUSY_TIMEOUT, LAYOUT};
use crate::{DatabaseId, DatabaseSummary};

/// What the file of a record database is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DatabaseCondition {
    /// There is no file.
    Missing,
    /// It opens, passes SQLite's own check, and says whose it is.
    Sound(DatabaseSummary),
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

/// Returns what the database with `id` under `state_directory` is.
#[must_use]
pub fn inspect_database(state_directory: &Path, id: &DatabaseId) -> DatabaseCondition {
    let file = database_file(state_directory, id);
    match std::fs::metadata(&file) {
        Ok(metadata) if !metadata.is_file() => DatabaseCondition::Unreadable,
        Ok(metadata) if metadata.len() == 0 => DatabaseCondition::Empty,
        // Asked first, since SQLite's own report of a refused permission is not told apart from other failures.
        Ok(_) if std::fs::File::open(&file).is_err() => DatabaseCondition::Unreadable,
        Ok(_) if is_no_database(&file) => DatabaseCondition::Damaged,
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

/// Whether the file is damaged as far as can be told from its first bytes, which spares opening it: SQLite adds or
/// removes files beside one it is given, and those are part of what was damaged. A journal that may be played back is
/// left to SQLite to judge, as it can restore the start of a file.
pub(crate) fn is_no_database(file: &Path) -> bool {
    !begins_as_a_database(file) && !may_be_played_back(file)
}

/// How every SQLite database file begins.
const MAGIC: &[u8; 16] = b"SQLite format 3\0";

/// Whether the file starts as a database does. An empty one, and one that cannot be read, are left for SQLite to
/// report.
fn begins_as_a_database(file: &Path) -> bool {
    let mut start = [0_u8; 16];
    match std::fs::File::open(file).and_then(|mut file| file.read_exact(&mut start)) {
        Ok(()) => &start == MAGIC,
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
            std::fs::metadata(file).is_ok_and(|metadata| metadata.len() == 0)
        }
        Err(_) => true,
    }
}

/// Whether there is a rollback journal SQLite would look at: one whose first byte is not zero.
fn may_be_played_back(file: &Path) -> bool {
    let mut journal = file.as_os_str().to_owned();
    journal.push("-journal");
    let mut first = [0_u8; 1];
    std::fs::File::open(journal)
        .and_then(|mut journal| journal.read_exact(&mut first))
        .is_ok()
        && first[0] != 0
}

fn probe(file: &Path) -> rusqlite::Result<DatabaseCondition> {
    let connection =
        Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    connection.busy_timeout(BUSY_TIMEOUT)?;
    let layout: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if layout != LAYOUT {
        return Ok(DatabaseCondition::Incompatible);
    }
    let checked: String = connection.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    if checked != "ok" {
        return Ok(DatabaseCondition::Damaged);
    }
    Ok(read_summary(&connection)?.map_or(DatabaseCondition::Incompatible, DatabaseCondition::Sound))
}

#[cfg(test)]
#[path = "condition_test.rs"]
mod tests;
