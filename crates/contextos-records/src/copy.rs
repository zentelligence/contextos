//! A base kept as a copy of its notes, and the one step that makes the database its primary store.
//!
//! A copy may be replaced at any time, since the notes hold everything in it. A primary is the only full copy of its
//! records, so nothing here writes notes over one, whatever the caller believes it to be.

use std::collections::BTreeMap;

use contextos_core::ContentHash;
use rusqlite::params;
use time::OffsetDateTime;

use crate::database::writing;
use crate::{BaseRecords, BaseRole, Export, Record, RecordsError};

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
#[derive(Clone, Copy, Debug, Default)]
pub struct CopyChanges<'a> {
    /// The paths whose records, and what was noted of their notes, no longer stand.
    pub stale: &'a [String],
    /// The notes to store, each in place of any record at its path.
    pub notes: &'a [NoteCopy<'a>],
    /// Each prefix with a number to count as used under it. A count is only ever raised.
    pub counts: &'a [(String, u64)],
}

impl BaseRecords<'_> {
    /// Returns whether the database is the base's primary store or a copy of its notes.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn role(&self) -> Result<BaseRole, RecordsError> {
        let role = self
            .connection
            .prepare_cached("SELECT role FROM bases WHERE id = ?")?
            .query_row(params![self.number], |row| row.get(0))?;
        Ok(role)
    }

    /// Brings the copy up to date in one transaction: what is stale is removed first, so that an id or a path passing
    /// from one note to another is free to be taken, then each note is stored with what it was copied from, then the
    /// counts are raised. Columns the template has gained are added with the first note.
    ///
    /// # Errors
    ///
    /// Refuses a primary base, a record that does not fit the columns or takes another's id, and returns a storage
    /// failure. Either way the database is left as it was.
    pub fn apply_copies(&mut self, changes: CopyChanges<'_>) -> Result<(), RecordsError> {
        let transaction = writing(self.connection)?;
        self.apply_within(changes)?;
        transaction.commit()?;
        Ok(())
    }

    /// Makes the database the copy's primary store, in one transaction with `changes` and with `verify`, which reads
    /// what the base then holds. Nothing turns it back.
    ///
    /// # Errors
    ///
    /// As [`Self::apply_copies`], and whatever `verify` refuses, leaving the database as it was.
    pub fn promote<E: From<RecordsError>>(
        &mut self,
        changes: CopyChanges<'_>,
        verify: impl FnOnce(&Self) -> Result<(), E>,
    ) -> Result<(), E> {
        let transaction = writing(self.connection)?;
        self.apply_within(changes)?;
        verify(self)?;
        self.set_role(BaseRole::Primary)?;
        transaction.commit().map_err(RecordsError::from)?;
        Ok(())
    }

    /// Sets what the database is to the base, within the caller's transaction.
    pub(crate) fn set_role(&self, role: BaseRole) -> Result<(), RecordsError> {
        self.connection
            .prepare_cached("UPDATE bases SET role = ? WHERE id = ?")?
            .execute(params![role, self.number])?;
        Ok(())
    }

    /// Stores `changes` within the caller's transaction, unless the base is primary.
    pub(crate) fn apply_within(&self, changes: CopyChanges<'_>) -> Result<(), RecordsError> {
        if changes.stale.is_empty() && changes.notes.is_empty() && changes.counts.is_empty() {
            return Ok(());
        }
        if self.role()? == BaseRole::Primary {
            return Err(RecordsError::Primary {
                base: self.base.clone(),
            });
        }
        for path in changes.stale {
            self.remove(path)?;
            self.remove_export(path)?;
        }
        if !changes.notes.is_empty() {
            self.add_new_columns()?;
        }
        for note in changes.notes {
            let path = note.record.path.as_str();
            self.remove(path)?;
            let export = Export {
                revision: self.insert_within(note.record, note.created, note.modified)?,
                hash: note.source.clone(),
                exported: note.copied,
            };
            self.put_export(path, &export)?;
        }
        for (prefix, number) in changes.counts {
            let number = i64::try_from(*number).unwrap_or(i64::MAX);
            if number > 0 {
                self.raise(prefix, number)?;
            }
        }
        Ok(())
    }

    /// Returns every path that holds a record or a row, with the hash of the note bytes its record was copied from, or
    /// `None` where the two do not agree.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn copies(&self) -> Result<BTreeMap<String, Option<ContentHash>>, RecordsError> {
        let copies = self
            .connection
            .prepare_cached(&copies_sql(&self.table))?
            .query_map(params![self.number], |row| {
                let hash: Option<String> = row.get(1)?;
                Ok((
                    row.get::<_, String>(0)?,
                    hash.and_then(|hash| ContentHash::try_from(hash).ok()),
                ))
            })?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
        Ok(copies)
    }
}

/// The query for [`BaseRecords::copies`], with the base's number as `?1`.
pub(crate) fn copies_sql(table: &str) -> String {
    format!(
        "SELECT r._path AS path, CASE WHEN e.revision = r._revision THEN e.hash END FROM {table} r \
         LEFT JOIN exports e ON e.base = ?1 AND e.path = r._path COLLATE BINARY \
         UNION ALL SELECT e.path, NULL FROM exports e \
         LEFT JOIN {table} r ON r._path = e.path COLLATE BINARY WHERE e.base = ?1 AND r._path IS NULL"
    )
}

#[cfg(test)]
#[path = "copy_test.rs"]
mod tests;
