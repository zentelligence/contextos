//! Whether a record database can be read, found without changing it or anything beside it.
//!
//! The file is opened read-only. SQLite then plays back no journal and removes none, so a database left part-way
//! through a write is reported as that, and is neither finished nor taken for damage.
//!
//! To judge a database, only SQLite opens it or anything beside it. The host drops every lock a process holds on a file
//! when the process closes any one descriptor of it, so reading a database directly would unlock it under a write in
//! progress, and another process could then play the unfinished write back over it. SQLite keeps count of its own
//! descriptors, and what else is asked here comes from the file's metadata, which opens nothing.

use std::fmt::Write as _;
use std::path::Path;

use rusqlite::{Connection, ErrorCode, OpenFlags};

use crate::identity::{database_file, read_summary};
use crate::patience;
use crate::store::LAYOUT;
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

/// The length of a file SQLite takes for empty although it is not.
const STUB: u64 = 1;

/// Whether the file is damaged as far as can be told from its start, which spares opening it for its contents: SQLite
/// adds or removes files beside one it is given so, and those are part of what was damaged. A journal that may be
/// played back is left to SQLite to judge, as it can restore the start of a file.
pub(crate) fn is_no_database(file: &Path) -> bool {
    if std::fs::metadata(file).is_ok_and(|metadata| metadata.len() == STUB) {
        return true;
    }
    refused_as_no_database(glance(file)) && !may_be_played_back(file)
}

fn refused_as_no_database<T>(opened: rusqlite::Result<T>) -> bool {
    opened
        .err()
        .is_some_and(|error| error.sqlite_error_code() == Some(ErrorCode::NotADatabase))
}

/// Reads the layout from the database's own file alone. SQLite is told the file cannot change, so it takes no lock and
/// neither reads nor makes anything beside it, while still keeping its descriptor apart from other connections' locks.
/// Only the start of the file is relied on, which no write to a database alters.
fn glance(file: &Path) -> rusqlite::Result<i64> {
    let connection = Connection::open_with_flags(
        immutable_uri(file),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI,
    )?;
    connection.pragma_query_value(None, "user_version", |row| row.get(0))
}

/// The URI that opens `file` as one that cannot change. Every byte that could be read as URI syntax is escaped.
fn immutable_uri(file: &Path) -> String {
    let mut path = file.as_os_str().as_encoded_bytes().to_vec();
    if cfg!(windows) {
        for byte in &mut path {
            if *byte == b'\\' {
                *byte = b'/';
            }
        }
    }
    let mut uri = String::from(match path.as_slice() {
        [b'/', ..] => "file://",
        [_, b':', ..] if cfg!(windows) => "file:///",
        _ => "file:",
    });
    for byte in path {
        if byte.is_ascii_alphanumeric() || b"/-_.:".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri.push_str("?immutable=1");
    uri
}

/// Whether there is a rollback journal SQLite would play back. It is not asked beside a write-ahead log, which no
/// database of this server's has and which opening would add to.
fn may_be_played_back(file: &Path) -> bool {
    let beside = |suffix: &str| {
        let mut name = file.as_os_str().to_owned();
        name.push(suffix);
        std::fs::metadata(name).ok()
    };
    beside("-journal").is_some_and(|journal| journal.len() > 0)
        && beside("-wal").is_none()
        && look(file)
            .err()
            .is_some_and(|error| error.sqlite_error_code() == Some(ErrorCode::ReadOnly))
}

/// Opens the database without writing, returning the connection and the layout its header names.
fn look(file: &Path) -> rusqlite::Result<(Connection, i64)> {
    let connection =
        Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    connection.busy_timeout(patience::wait_for(file))?;
    let layout = connection.pragma_query_value(None, "user_version", |row| row.get(0));
    Ok((connection, patience::heard(file, layout)?))
}

fn probe(file: &Path) -> rusqlite::Result<DatabaseCondition> {
    let (connection, layout) = look(file)?;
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
