//! The notes generated from a base's records: one row per note, saying what was last written there.
//!
//! Kept apart from the records themselves, so that writing a note changes nothing about its record, and so that a row
//! outlives its record and the note can still be told from a file written by someone else.

use contextos_core::ContentHash;
use rusqlite::{OptionalExtension, params};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::connection::time_text;
use crate::database::writing;
use crate::records::{range_below, unreadable};
use crate::relative::{Folder, Reach, folder_of};
use crate::{BaseRecords, RecordsError};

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

impl BaseRecords<'_> {
    /// Returns the paths whose notes are still to be dealt with, in path order: each record with no row or a revision
    /// its row does not have, when every record has a note, and each row with no record.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn pending_exports(&self, exporting: Exporting) -> Result<Vec<String>, RecordsError> {
        self.reading(|folder| self.paths(folder, &pending_sql(&self.table, exporting), params![self.number]))
    }

    /// Returns every path below the folder `folder` that holds a record or has a row, in path order.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn paths_below(&self, folder: &str) -> Result<Vec<String>, RecordsError> {
        self.reading(|own| {
            let below = match own.reach(folder) {
                Reach::Within(below) => range_below(below).0,
                Reach::Above => String::new(),
                Reach::Apart => return Ok(Vec::new()),
            };
            let sql = format!(
                "SELECT _path COLLATE BINARY AS path FROM {} WHERE substr(_path, 1, length(?1)) = ?1 COLLATE BINARY \
                 UNION SELECT path FROM exports WHERE base = ?2 AND substr(path, 1, length(?1)) = ?1 ORDER BY path",
                self.table
            );
            self.paths(own, &sql, params![below, self.number])
        })
    }

    /// Returns the row for the note at exactly `path`.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn export(&self, path: &str) -> Result<Option<Export>, RecordsError> {
        self.reading(|folder| {
            let Some(stored) = folder.below(path) else {
                return Ok(None);
            };
            let export = self
                .connection
                .prepare_cached("SELECT revision, hash, exported FROM exports WHERE base = ? AND path = ?")?
                .query_row(params![self.number, stored], |row| {
                    let exported: String = row.get(2)?;
                    Ok(Export {
                        revision: row.get(0)?,
                        hash: ContentHash::try_from(row.get::<_, String>(1)?)
                            .map_err(|error| unreadable(1, Box::new(error)))?,
                        exported: OffsetDateTime::parse(&exported, &Rfc3339)
                            .map_err(|error| unreadable(2, Box::new(error)))?,
                    })
                })
                .optional()?;
            Ok(export)
        })
    }

    /// Stores what was written to the note at `path`, replacing any earlier row.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn record_export(&mut self, path: &str, export: &Export) -> Result<(), RecordsError> {
        let transaction = writing(self.connection)?;
        self.put_export(&folder_of(self.connection, self.number)?, path, export)?;
        transaction.commit()?;
        Ok(())
    }

    /// Removes the row for the note at `path`, if there is one.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn forget_export(&mut self, path: &str) -> Result<(), RecordsError> {
        let transaction = writing(self.connection)?;
        self.remove_export(&folder_of(self.connection, self.number)?, path)?;
        transaction.commit()?;
        Ok(())
    }

    pub(crate) fn put_export(&self, folder: &Folder, path: &str, export: &Export) -> Result<(), RecordsError> {
        let stored = self.stored_path(folder, path)?;
        self.connection
            .prepare_cached(
                "INSERT OR REPLACE INTO exports (base, path, revision, hash, exported) VALUES (?, ?, ?, ?, ?)",
            )?
            .execute(params![
                self.number,
                stored,
                export.revision,
                <&str>::from(&export.hash),
                time_text(export.exported)
            ])?;
        Ok(())
    }

    pub(crate) fn remove_export(&self, folder: &Folder, path: &str) -> Result<(), RecordsError> {
        let Some(stored) = folder.below(path) else {
            return Ok(());
        };
        self.connection
            .prepare_cached("DELETE FROM exports WHERE base = ? AND path = ?")?
            .execute(params![self.number, stored])?;
        Ok(())
    }

    /// Moves the row of a moved note, taking the place of any row already at the new path.
    pub(crate) fn move_export(&self, folder: &Folder, from: &str, to: &str) -> Result<(), RecordsError> {
        let Some(held) = folder.below(from) else {
            return Ok(());
        };
        let stored = self.stored_path(folder, to)?;
        self.connection
            .prepare_cached("UPDATE OR REPLACE exports SET path = ? WHERE base = ? AND path = ?")?
            .execute(params![stored, self.number, held])?;
        Ok(())
    }
}

/// The query for [`BaseRecords::pending_exports`], with the base's number as `?1`.
fn pending_sql(table: &str, exporting: Exporting) -> String {
    let ahead = match exporting {
        Exporting::Every => format!(
            "SELECT r._path AS path FROM {table} r \
             LEFT JOIN exports e ON e.base = ?1 AND e.path = r._path COLLATE BINARY \
             WHERE e.path IS NULL OR e.revision <> r._revision \
             UNION "
        ),
        Exporting::Removals => String::new(),
    };
    format!(
        "{ahead}SELECT e.path AS path FROM exports e \
         LEFT JOIN {table} r ON r._path = e.path COLLATE BINARY \
         WHERE e.base = ?1 AND r._path IS NULL \
         ORDER BY path"
    )
}

#[cfg(test)]
#[path = "exports_test.rs"]
mod tests;
