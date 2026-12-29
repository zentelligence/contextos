//! A database kept as a copy of a base's notes, and the one step that makes it the base's primary store.
//!
//! A copy may be replaced at any time, since the notes hold everything in it. A primary is the only full copy of its
//! records, so nothing here replaces one, whatever the caller believes it to be.

use std::collections::BTreeMap;

use contextos_core::ContentHash;
use rusqlite::{OptionalExtension, params};
use time::OffsetDateTime;

use crate::store::storage_error;
use crate::{DatabaseRole, Record, RecordDatabase, RecordsError, SqliteRecords};

/// A record as copied from a note, with the times the note's file had.
#[derive(Clone, Copy, Debug)]
pub struct NoteCopy<'a> {
    pub record: &'a Record,
    /// The hash of the note's own bytes, which may be laid out differently from the record written out.
    pub source: &'a ContentHash,
    pub created: OffsetDateTime,
    pub modified: OffsetDateTime,
    /// When the copy was made, for reporting only.
    pub copied: OffsetDateTime,
}

impl SqliteRecords {
    /// Returns whether this database is its base's primary store or a copy of its notes.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn role(&self) -> Result<DatabaseRole, RecordsError> {
        self.connection
            .query_row("SELECT role FROM owner", [], |row| row.get(0))
            .map_err(|source| storage_error(&self.base, source))
    }

    /// Makes this database its base's primary store, in one transaction. Nothing turns it back.
    ///
    /// # Errors
    ///
    /// Returns a storage failure, leaving the database as it was.
    pub fn promote(&mut self) -> Result<(), RecordsError> {
        self.connection
            .execute("UPDATE owner SET role = ?", params![DatabaseRole::Primary])
            .map(|_| ())
            .map_err(|source| storage_error(&self.base, source))
    }

    /// Builds an empty copy in place of the one there is, for columns the old one cannot hold.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::Primary`] when the database there is a primary store, and otherwise why it cannot be
    /// read or the new one made. Either way the database there is left as it is.
    pub fn replace(database: RecordDatabase) -> Result<Self, RecordsError> {
        let held = crate::database_summary(&database.state_directory, &database.id)?;
        match held {
            Some(summary) if summary.role == DatabaseRole::Secondary => Self::build(database),
            Some(_) => Err(RecordsError::Primary {
                base: database.owner.base,
            }),
            None => Self::create(database),
        }
    }

    /// Stores what the note at `note.record.path` holds in place of any record there, and notes what it was copied
    /// from. A copy that is interrupted leaves no matching row, so it is made again.
    ///
    /// # Errors
    ///
    /// Refuses a record that does not fit the columns or takes another's id.
    pub fn copy_note(&mut self, note: NoteCopy<'_>) -> Result<(), RecordsError> {
        let path = note.record.path.as_str();
        self.delete_paths(std::slice::from_ref(&note.record.path))?;
        self.insert_dated(note.record, note.created, note.modified)?;
        let revision = self.get(path)?.revision;
        self.record_export(
            path,
            &crate::Export {
                revision,
                hash: note.source.clone(),
                exported: note.copied,
            },
        )
    }

    /// Removes the records at `paths` and what was noted of their notes.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn remove_copies(&mut self, paths: &[String]) -> Result<(), RecordsError> {
        self.delete_paths(paths)?;
        paths.iter().try_for_each(|path| self.forget_export(path))
    }

    /// Returns every path that holds a record or a row, with the hash of the note bytes its record was copied from, or
    /// `None` where the two do not agree.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn copies(&self) -> Result<BTreeMap<String, Option<ContentHash>>, RecordsError> {
        let read = || {
            self.connection
                .prepare(
                    "SELECT r._path AS path, CASE WHEN e.revision = r._revision THEN e.hash END FROM records r \
                     LEFT JOIN exports e ON e.path = r._path COLLATE BINARY \
                     UNION ALL SELECT e.path, NULL FROM exports e \
                     LEFT JOIN records r ON r._path = e.path COLLATE BINARY WHERE r._path IS NULL",
                )?
                .query_map([], |row| {
                    let hash: Option<String> = row.get(1)?;
                    Ok((
                        row.get::<_, String>(0)?,
                        hash.and_then(|hash| ContentHash::try_from(hash).ok()),
                    ))
                })?
                .collect::<rusqlite::Result<BTreeMap<_, _>>>()
        };
        read().map_err(|source| storage_error(&self.base, source))
    }

    /// Counts `number` as used under `prefix`. A count is only ever raised.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn raise_key(&mut self, prefix: &str, number: u64) -> Result<(), RecordsError> {
        let held: Option<i64> = self
            .connection
            .query_row("SELECT last FROM counters WHERE prefix = ?", params![prefix], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|source| storage_error(&self.base, source))?;
        let number = i64::try_from(number).unwrap_or(i64::MAX);
        if number == 0 || held.is_some_and(|held| held >= number) {
            return Ok(());
        }
        self.connection
            .execute(
                "INSERT INTO counters (prefix, last) VALUES (?, ?) \
                 ON CONFLICT (prefix) DO UPDATE SET last = max(last, excluded.last)",
                params![prefix, number],
            )
            .map(|_| ())
            .map_err(|source| storage_error(&self.base, source))
    }
}

#[cfg(test)]
#[path = "copy_test.rs"]
mod tests;
