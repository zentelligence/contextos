//! How the database file is connected to. It may be the only copy of a base's records, so it is opened for durability
//! rather than speed: a rollback journal, which leaves one self-contained file between writes, and full syncing.
//!
//! Only SQLite opens the database or anything beside it. The host drops every lock a process holds on a file when the
//! process closes any one descriptor of it, so reading a database directly would unlock it under a write in progress,
//! and another process could then play the unfinished write back over it. SQLite keeps count of its own descriptors,
//! and what else is asked here comes from the file's metadata, which opens nothing.

use std::fmt::Write as _;
use std::path::Path;

use rusqlite::{Connection, ErrorCode, OpenFlags};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::database::Access;
use crate::layout::LAYOUT;
use crate::{RecordsError, patience};

/// Room for every distinct statement of many bases, so that none is compiled again for the next record.
const CACHED_STATEMENTS: usize = 256;
/// The length of a file SQLite takes for empty although it is not.
const STUB: u64 = 1;

/// Connects with the means to write, creating the file only when `extra` asks for it.
pub(crate) fn connect(file: &Path, extra: OpenFlags) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | extra;
    let connection = Connection::open_with_flags(file, flags)?;
    connection.busy_timeout(patience::wait_for(file))?;
    connection.set_prepared_statement_cache_capacity(CACHED_STATEMENTS);
    connection.pragma_update(None, "journal_mode", "DELETE")?;
    connection.pragma_update(None, "synchronous", "EXTRA")?;
    // macOS otherwise leaves a flushed commit in the drive's own cache. Elsewhere this changes nothing.
    connection.pragma_update(None, "fullfsync", "ON")?;
    Ok(connection)
}

/// Connects without the means to write, so that nothing is played back, converted, or created.
pub(crate) fn connect_to_look(file: &Path) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = Connection::open_with_flags(file, flags)?;
    connection.busy_timeout(patience::wait_for(file))?;
    connection.set_prepared_statement_cache_capacity(CACHED_STATEMENTS);
    Ok(connection)
}

/// Connects to a database that is there, refusing one laid out in a way this server does not know. The connection can
/// write only when `access` asks for one.
pub(crate) fn connect_as(access: Access, file: &Path) -> Result<Connection, RecordsError> {
    let failed = |source: rusqlite::Error| match source {
        // A connection that cannot write is refused a database whose journal is still to be played back.
        rusqlite::Error::SqliteFailure(error, _) if access == Access::Look && error.code == ErrorCode::ReadOnly => {
            RecordsError::Interrupted
        }
        source => RecordsError::from(source),
    };
    if is_no_database(file) {
        return Err(RecordsError::Damaged);
    }
    let connected = match access {
        Access::Change => connect(file, OpenFlags::empty()),
        Access::Look => connect_to_look(file),
    };
    let opened = connected.and_then(|connection| {
        let layout: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        Ok((connection, layout))
    });
    let (connection, layout) = patience::heard(file, opened).map_err(failed)?;
    if layout != LAYOUT {
        return Err(RecordsError::Incompatible);
    }
    Ok(connection)
}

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

/// Connects to the database's own file alone. SQLite is told the file cannot change, so it takes no lock and neither
/// reads nor makes anything beside it, while still keeping its descriptor apart from other connections' locks.
pub(crate) fn connect_immutable(file: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(
        immutable_uri(file),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI,
    )
}

/// Reads the layout from the database's own file alone. Only the start of the file is relied on, which no write to a
/// database alters.
fn glance(file: &Path) -> rusqlite::Result<i64> {
    connect_immutable(file)?.pragma_query_value(None, "user_version", |row| row.get(0))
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
    let refused_to_read = || {
        let layout = connect_to_look(file)
            .and_then(|connection| connection.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0)));
        patience::heard(file, layout)
            .err()
            .is_some_and(|error| error.sqlite_error_code() == Some(ErrorCode::ReadOnly))
    };
    beside("-journal").is_some_and(|journal| journal.len() > 0) && beside("-wal").is_none() && refused_to_read()
}

/// A moment as text, keeping its offset and every fraction of a second.
pub(crate) fn time_text(moment: OffsetDateTime) -> String {
    moment.format(&Rfc3339).unwrap_or_else(|_| moment.to_string())
}
