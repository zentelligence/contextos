//! A database kept as a copy of a base's notes, and the one step that makes it the base's primary store.
//!
//! A copy may be replaced at any time, since the notes hold everything in it. A primary is the only full copy of its
//! records, so nothing here replaces one, whatever the caller believes it to be.

use std::collections::BTreeMap;

use contextos_core::ContentHash;
use rusqlite::params;
use time::OffsetDateTime;

use crate::exports::put_row;
use crate::store::{raise, storage_error, store, write_error};
use crate::{DatabaseRole, Export, Record, RecordDatabase, RecordsError, SqliteRecords};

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

/// What brings a copy up to date with its base's notes.
#[derive(Clone, Copy, Debug)]
pub struct CopyChanges<'a> {
    /// The paths whose records, and what was noted of their notes, no longer stand.
    pub stale: &'a [String],
    /// The notes to store, each in place of any record at its path.
    pub notes: &'a [NoteCopy<'a>],
    /// Each prefix with a number to count as used under it. A count is only ever raised.
    pub counts: &'a [(String, u64)],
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

    /// Brings the copy up to date in one transaction: what is stale is removed first, so that an id or a path passing
    /// from one note to another is free to be taken, then each note is stored with what it was copied from, then the
    /// counts are raised. Columns the template has gained are added with the first note.
    ///
    /// # Errors
    ///
    /// Refuses a record that does not fit the columns or takes another's id, and returns a storage failure. Either way
    /// the database is left as it was.
    pub fn apply_copies(&mut self, changes: CopyChanges<'_>) -> Result<(), RecordsError> {
        let base = &self.base;
        let failed = |source| storage_error(base, source);
        let transaction = self.writing()?;
        let remove = |path: &str| transaction.execute("DELETE FROM records WHERE _path = ?", params![path]);
        for path in changes.stale {
            remove(path).map_err(failed)?;
            transaction
                .execute("DELETE FROM exports WHERE path = ?", params![path])
                .map_err(failed)?;
        }
        if !changes.notes.is_empty() {
            self.add_columns(&transaction)?;
        }
        for note in changes.notes {
            let path = note.record.path.as_str();
            remove(path).map_err(failed)?;
            let (sql, values) = self.insertion(note.record, note.created, note.modified)?;
            store(&transaction, note.record, &sql, values).map_err(|source| write_error(base, path, source))?;
            let revision = transaction
                .query_row("SELECT _revision FROM records WHERE _path = ?", params![path], |row| {
                    row.get(0)
                })
                .map_err(failed)?;
            let row = Export {
                revision,
                hash: note.source.clone(),
                exported: note.copied,
            };
            put_row(&transaction, path, &row).map_err(failed)?;
        }
        for (prefix, number) in changes.counts {
            let number = i64::try_from(*number).unwrap_or(i64::MAX);
            if number > 0 {
                raise(&transaction, prefix, number).map_err(failed)?;
            }
        }
        transaction.commit().map_err(failed)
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
                .prepare(COPIES)?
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
}

/// The query for [`SqliteRecords::copies`].
pub(crate) const COPIES: &str = "SELECT r._path AS path, CASE WHEN e.revision = r._revision THEN e.hash END FROM records r \
     LEFT JOIN exports e ON e.path = r._path COLLATE BINARY \
     UNION ALL SELECT e.path, NULL FROM exports e \
     LEFT JOIN records r ON r._path = e.path COLLATE BINARY WHERE r._path IS NULL";

#[cfg(test)]
#[path = "copy_test.rs"]
mod tests;
