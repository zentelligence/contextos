//! The notes generated from a base's records: one row per note, saying what was last written there.
//!
//! Kept apart from the records themselves, so that writing a note changes nothing about its record, and so that a row
//! outlives its record and the note can still be told from a file written by someone else.

use contextos_core::ContentHash;
use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::store::{storage_error, time_text};
use crate::{RecordsError, SqliteRecords};

/// What was last written to one generated note.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Export {
    /// The revision of the record the note was written from.
    pub revision: i64,
    /// The hash of the exact bytes written.
    pub hash: ContentHash,
    /// When it was written, for reporting only.
    pub exported: OffsetDateTime,
}

/// Which notes are being kept up to date.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Exporting {
    /// Every record has a note.
    Every,
    /// No note is written, and only those whose records are gone are removed.
    Removals,
}

impl SqliteRecords {
    /// Returns the paths whose notes are still to be dealt with, in path order: each record with no row or a revision
    /// its row does not have, when every record has a note, and each row with no record.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn pending_exports(&self, exporting: Exporting) -> Result<Vec<String>, RecordsError> {
        self.paths(&pending_sql(exporting), params![])
    }

    /// Returns every path below the folder `folder` that holds a record or has a row, in path order.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn paths_below(&self, folder: &str) -> Result<Vec<String>, RecordsError> {
        let below = format!("{folder}/");
        self.paths(
            "SELECT _path COLLATE BINARY AS path FROM records WHERE substr(_path, 1, length(?1)) = ?1 COLLATE BINARY \
             UNION SELECT path FROM exports WHERE substr(path, 1, length(?1)) = ?1 ORDER BY path",
            params![below],
        )
    }

    /// Returns the row for the note at exactly `path`.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn export(&self, path: &str) -> Result<Option<Export>, RecordsError> {
        self.connection
            .query_row(
                "SELECT revision, hash, exported FROM exports WHERE path = ?",
                params![path],
                |row| {
                    let unreadable = |index: usize, error: Box<dyn std::error::Error + Send + Sync>| {
                        rusqlite::Error::FromSqlConversionFailure(index, Type::Text, error)
                    };
                    let exported: String = row.get(2)?;
                    Ok(Export {
                        revision: row.get(0)?,
                        hash: ContentHash::try_from(row.get::<_, String>(1)?)
                            .map_err(|error| unreadable(1, Box::new(error)))?,
                        exported: OffsetDateTime::parse(&exported, &Rfc3339)
                            .map_err(|error| unreadable(2, Box::new(error)))?,
                    })
                },
            )
            .optional()
            .map_err(|source| storage_error(&self.base, source))
    }

    /// Stores what was written to the note at `path`, replacing any earlier row.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn record_export(&mut self, path: &str, export: &Export) -> Result<(), RecordsError> {
        put_row(&self.connection, path, export).map_err(|source| storage_error(&self.base, source))
    }

    /// Removes the row for the note at `path`, if there is one.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn forget_export(&mut self, path: &str) -> Result<(), RecordsError> {
        self.connection
            .execute("DELETE FROM exports WHERE path = ?", params![path])
            .map(|_| ())
            .map_err(|source| storage_error(&self.base, source))
    }

    fn paths(&self, sql: &str, values: impl rusqlite::Params) -> Result<Vec<String>, RecordsError> {
        let read = || {
            self.connection
                .prepare(sql)?
                .query_map(values, |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()
        };
        read().map_err(|source| storage_error(&self.base, source))
    }
}

/// The query for [`SqliteRecords::pending_exports`].
fn pending_sql(exporting: Exporting) -> String {
    let ahead = match exporting {
        Exporting::Every => {
            "SELECT r._path AS path FROM records r \
             LEFT JOIN exports e ON e.path = r._path COLLATE BINARY \
             WHERE e.path IS NULL OR e.revision <> r._revision \
             UNION "
        }
        Exporting::Removals => "",
    };
    format!(
        "{ahead}SELECT e.path AS path FROM exports e \
         LEFT JOIN records r ON r._path = e.path COLLATE BINARY \
         WHERE r._path IS NULL \
         ORDER BY path"
    )
}

/// The table of rows, created with the rest of the database.
pub(crate) const TABLE: &str = "CREATE TABLE exports (path TEXT NOT NULL PRIMARY KEY, revision INTEGER NOT NULL, \
     hash TEXT NOT NULL, exported TEXT NOT NULL) STRICT;";

/// Stores the row of the note at `path`, in place of any there.
pub(crate) fn put_row(connection: &Connection, path: &str, export: &Export) -> rusqlite::Result<()> {
    connection
        .execute(
            "INSERT OR REPLACE INTO exports (path, revision, hash, exported) VALUES (?, ?, ?, ?)",
            params![
                path,
                export.revision,
                <&str>::from(&export.hash),
                time_text(export.exported)
            ],
        )
        .map(|_| ())
}

/// Moves the row of a moved note, taking the place of any row already at the new path.
pub(crate) fn move_row(transaction: &Transaction<'_>, from: &str, to: &str) -> rusqlite::Result<()> {
    transaction
        .execute(
            "UPDATE OR REPLACE exports SET path = ? WHERE path = ?",
            params![to, from],
        )
        .map(|_| ())
}

#[cfg(test)]
#[path = "exports_test.rs"]
mod tests;
