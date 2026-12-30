//! The tables of the database: the register of bases, the tables every base shares, and one records table for each.

use rusqlite::{Connection, params};

use crate::columns::ID;
use crate::values::{quoted, sql_type};
use crate::{ColumnType, RecordColumns};

/// The layout of the tables below, kept in `user_version`.
pub(crate) const LAYOUT: i64 = 4;

/// The tables every database has, whatever bases it holds.
pub(crate) const SHARED_TABLES: [&str; 4] = ["bases", "columns", "counters", "exports"];

/// Creates the empty database. A base's `id` numbers its records table and is never given out again.
pub(crate) fn lay_out(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch(
        "BEGIN;
         CREATE TABLE bases (id INTEGER PRIMARY KEY AUTOINCREMENT, base_id TEXT NOT NULL UNIQUE, \
             path TEXT NOT NULL UNIQUE, folder TEXT NOT NULL, subfolders INTEGER NOT NULL, role TEXT NOT NULL, \
             revision INTEGER NOT NULL) STRICT;
         CREATE TABLE columns (base INTEGER NOT NULL, name TEXT NOT NULL, type TEXT NOT NULL, \
             PRIMARY KEY (base, name)) STRICT;
         CREATE TABLE counters (base INTEGER NOT NULL, prefix TEXT NOT NULL COLLATE NOCASE, last INTEGER NOT NULL, \
             PRIMARY KEY (base, prefix)) STRICT;
         CREATE TABLE exports (base INTEGER NOT NULL, path TEXT NOT NULL, revision INTEGER NOT NULL, \
             hash TEXT NOT NULL, exported TEXT NOT NULL, PRIMARY KEY (base, path)) STRICT;",
    )?;
    connection.pragma_update(None, "user_version", LAYOUT)?;
    connection.execute_batch("COMMIT")
}

/// The name of the records table of the base numbered `number`. A number is all it is made of, so no text reaches SQL
/// by way of it.
pub(crate) fn records_table(number: i64) -> String {
    format!("records_{number}")
}

/// Creates the records table of the base numbered `number` and notes its declared columns. Internal columns start with
/// an underscore, which no declared column can.
pub(crate) fn create_records(connection: &Connection, number: i64, columns: &RecordColumns) -> rusqlite::Result<()> {
    let table = records_table(number);
    let fields: Vec<String> = columns
        .fields()
        .map(|(name, column_type)| {
            let rule = if name == ID {
                " NOT NULL UNIQUE COLLATE NOCASE"
            } else {
                ""
            };
            format!("{} {}{rule}", quoted(name), sql_type(column_type))
        })
        .collect();
    // `_path`, like the path of a generated note, holds only what lies below the base's folder, which the register
    // holds once.
    // Paths are unique without regard to case, but a note's row is matched to its record exactly, which the primary
    // key's index cannot answer, hence the second index on them.
    connection.execute_batch(&format!(
        "CREATE TABLE {table} (_path TEXT NOT NULL PRIMARY KEY COLLATE NOCASE, {}, _body TEXT NOT NULL, \
             _content_hash TEXT NOT NULL, _size INTEGER NOT NULL, _created TEXT NOT NULL, _modified TEXT NOT NULL, \
             _revision INTEGER NOT NULL) STRICT;
         CREATE INDEX {table}_path_exact ON {table} (_path COLLATE BINARY);",
        fields.join(", ")
    ))?;
    for column in columns.columns() {
        declare(connection, number, column.name(), column.column_type())?;
    }
    Ok(())
}

/// Notes that the base numbered `number` holds a declared column.
pub(crate) fn declare(
    connection: &Connection,
    number: i64,
    name: &str,
    column_type: ColumnType,
) -> rusqlite::Result<()> {
    connection
        .prepare_cached("INSERT INTO columns (base, name, type) VALUES (?, ?, ?)")?
        .execute(params![number, name, column_type.name()])
        .map(|_| ())
}
