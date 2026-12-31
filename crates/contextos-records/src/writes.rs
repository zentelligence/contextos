//! Changes to one base's records. Each is one transaction holding the record, the base's new revision, its key
//! counter, and any column the template has gained.

use contextos_core::ContentHash;
use rusqlite::types::Value as SqlValue;
use rusqlite::{ErrorCode, params, params_from_iter};
use serde_json::Value;
use time::OffsetDateTime;

use crate::columns::ID;
use crate::connection::time_text;
use crate::database::writing;
use crate::layout::declare;
use crate::records::held_columns;
use crate::relative::{Folder, folder_of};
use crate::values::{quoted, sql_type, sql_value};
use crate::{BaseRecords, Record, RecordColumnsError, RecordsError};

impl BaseRecords<'_> {
    /// Stores a new record.
    ///
    /// # Errors
    ///
    /// Refuses a record that does not fit the columns, or whose id or path is taken, storing nothing.
    pub fn insert(&mut self, record: &Record, now: OffsetDateTime) -> Result<(), RecordsError> {
        self.check(record)?;
        let transaction = writing(self.connection)?;
        self.add_new_columns()?;
        self.insert_within(&folder_of(self.connection, self.number)?, record, now, now)?;
        transaction.commit()?;
        Ok(())
    }

    /// Replaces the record at `record.path`.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::Conflict`] when the stored record is not the `expected` version, and refuses a record
    /// that does not fit the columns or takes another's id; either way nothing changes.
    pub fn update(&mut self, record: &Record, expected: &ContentHash, now: OffsetDateTime) -> Result<(), RecordsError> {
        self.check(record)?;
        let transaction = writing(self.connection)?;
        let folder = folder_of(self.connection, self.number)?;
        if folder.looked_up(&record.path).is_none() {
            return Err(self.not_found(&record.path));
        }
        let stored = self.stored_path(&folder, &record.path)?;
        self.add_new_columns()?;
        let revision = self.next_revision()?;
        let assignments: Vec<String> = self.stored_names().iter().map(|name| format!("{name} = ?")).collect();
        let sql = format!(
            "UPDATE {} SET {} WHERE _path = ? AND _content_hash = ?",
            self.table,
            assignments.join(", ")
        );
        let mut values = self.stored_values(record, stored, now, revision);
        values.push(SqlValue::Text(stored.to_owned()));
        values.push(SqlValue::Text(<&str>::from(expected).to_owned()));
        let changed = self
            .connection
            .prepare_cached(&sql)?
            .execute(params_from_iter(values))
            .map_err(|source| self.write_error(&record.path, source))?;
        if changed == 0 {
            // Dropping the transaction leaves the database as it was, columns and revision included.
            drop(transaction);
            return Err(self.why_unchanged(&record.path));
        }
        self.count_key(record)?;
        transaction.commit()?;
        Ok(())
    }

    /// Removes the record at `path`.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::Conflict`] when the stored record is not the `expected` version, and
    /// [`RecordsError::NotFound`] when there is none.
    pub fn delete(&mut self, path: &str, expected: &ContentHash) -> Result<(), RecordsError> {
        let transaction = writing(self.connection)?;
        let folder = folder_of(self.connection, self.number)?;
        let Some(stored) = folder.looked_up(path) else {
            return Err(self.not_found(path));
        };
        let changed = self
            .connection
            .prepare_cached(&format!(
                "DELETE FROM {} WHERE _path = ? AND _content_hash = ?",
                self.table
            ))?
            .execute(params![stored, <&str>::from(expected)])?;
        if changed == 0 {
            drop(transaction);
            return Err(self.why_unchanged(path));
        }
        self.next_revision()?;
        transaction.commit()?;
        Ok(())
    }

    /// Removes the records at `paths`, all or none. A path holding no record is passed over.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn delete_paths(&mut self, paths: &[String]) -> Result<(), RecordsError> {
        let transaction = writing(self.connection)?;
        let folder = folder_of(self.connection, self.number)?;
        let mut removed = 0;
        for path in paths {
            removed += self.remove(&folder, path)?;
        }
        if removed > 0 {
            self.next_revision()?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Moves the record at `from` to `to`, changing nothing else about it.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::NotFound`] when `from` holds none, and [`RecordsError::DuplicatePath`] when `to` holds
    /// another.
    pub fn move_record(&mut self, from: &str, to: &str) -> Result<(), RecordsError> {
        let transaction = writing(self.connection)?;
        let folder = folder_of(self.connection, self.number)?;
        if self.rename(&folder, from, to)? == 0 {
            drop(transaction);
            return Err(self.not_found(from));
        }
        self.move_export(&folder, from, to)?;
        self.next_revision()?;
        transaction.commit()?;
        Ok(())
    }

    /// Moves every record below the folder `from` to the same place below `to`, all or none, returning how many.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::DuplicatePath`] when a record already holds one of the new paths.
    pub fn move_folder(&mut self, from: &str, to: &str) -> Result<usize, RecordsError> {
        let below = format!("{from}/");
        let target = |path: &str| format!("{to}/{}", &path[below.len()..]);
        let transaction = writing(self.connection)?;
        let folder = folder_of(self.connection, self.number)?;
        let noted = self.paths_below(from)?;
        let mut moved = self.paths_around(from)?;
        // Only what lies below the folder moves, not a record standing at it or above it.
        moved.retain(|path| path.starts_with(&below));
        for path in &moved {
            self.rename(&folder, path, &target(path))?;
        }
        // Notes left without records lie in the folder too, and their rows go where the folder takes them.
        for path in &noted {
            self.move_export(&folder, path, &target(path))?;
        }
        if !moved.is_empty() {
            self.next_revision()?;
        }
        transaction.commit()?;
        Ok(moved.len())
    }

    /// Refuses a record that does not fit the columns or has no id.
    fn check(&self, record: &Record) -> Result<(), RecordColumnsError> {
        self.columns.check(&record.frontmatter)?;
        match record.frontmatter.get(ID).and_then(Value::as_str) {
            Some(id) if !id.is_empty() => Ok(()),
            _ => Err(RecordColumnsError::RequiredField { name: ID.to_owned() }),
        }
    }

    /// Stores a new record within the caller's transaction, whose table has every declared column, returning the
    /// revision it was given.
    pub(crate) fn insert_within(
        &self,
        folder: &Folder,
        record: &Record,
        created: OffsetDateTime,
        modified: OffsetDateTime,
    ) -> Result<i64, RecordsError> {
        self.check(record)?;
        let stored = self.stored_path(folder, &record.path)?;
        let revision = self.next_revision()?;
        let mut names = self.stored_names();
        names.push("_created".to_owned());
        let mut values = self.stored_values(record, stored, modified, revision);
        values.push(SqlValue::Text(time_text(created)));
        let slots = vec!["?"; names.len()].join(", ");
        let sql = format!("INSERT INTO {} ({}) VALUES ({slots})", self.table, names.join(", "));
        self.connection
            .prepare_cached(&sql)?
            .execute(params_from_iter(values))
            .map_err(|source| self.write_error(&record.path, source))?;
        self.count_key(record)?;
        Ok(revision)
    }

    /// Removes the record at `path`, if there is one, within the caller's transaction.
    pub(crate) fn remove(&self, folder: &Folder, path: &str) -> Result<usize, RecordsError> {
        let Some(stored) = folder.looked_up(path) else {
            return Ok(0);
        };
        let removed = self
            .connection
            .prepare_cached(&format!("DELETE FROM {} WHERE _path = ?", self.table))?
            .execute(params![stored])?;
        Ok(removed)
    }

    /// Stores the record at `from` as being at `to`, returning how many there were at `from`.
    fn rename(&self, folder: &Folder, from: &str, to: &str) -> Result<usize, RecordsError> {
        let Some(held) = folder.looked_up(from) else {
            return Ok(0);
        };
        let stored = self.stored_path(folder, to)?;
        self.connection
            .prepare_cached(&format!("UPDATE {} SET _path = ? WHERE _path = ?", self.table))?
            .execute(params![stored, held])
            .map_err(|source| self.write_error(to, source))
    }

    /// Adds, within the caller's transaction, the columns the template declares and the table lacks.
    pub(crate) fn add_new_columns(&self) -> Result<(), RecordsError> {
        let held = held_columns(self.connection, self.number, &self.base, self.columns)?;
        for column in self
            .columns
            .columns()
            .iter()
            .filter(|column| !held.contains(column.name()))
        {
            self.connection.execute_batch(&format!(
                "ALTER TABLE {} ADD COLUMN {} {}",
                self.table,
                quoted(column.name()),
                sql_type(column.column_type())
            ))?;
            declare(self.connection, self.number, column.name(), column.column_type())?;
        }
        Ok(())
    }

    /// Raises the base's revision and returns it. Taken from the register rather than the record, so a deleted and
    /// recreated record never repeats one.
    fn next_revision(&self) -> Result<i64, RecordsError> {
        let revision = self
            .connection
            .prepare_cached("UPDATE bases SET revision = revision + 1 WHERE id = ? RETURNING revision")?
            .query_row(params![self.number], |row| row.get(0))?;
        Ok(revision)
    }

    /// Counts the number of a record stored under a key as used.
    fn count_key(&self, record: &Record) -> Result<(), RecordsError> {
        match record.frontmatter.get(ID).and_then(Value::as_str).and_then(key_parts) {
            Some((prefix, number)) => self.raise(prefix, number),
            None => Ok(()),
        }
    }

    /// Counts `number` as used under `prefix`, writing nothing when a number that high already is.
    pub(crate) fn raise(&self, prefix: &str, number: i64) -> Result<(), RecordsError> {
        self.connection
            .prepare_cached(
                "INSERT INTO counters (base, prefix, last) VALUES (?, ?, ?) \
                 ON CONFLICT (base, prefix) DO UPDATE SET last = excluded.last WHERE excluded.last > last",
            )?
            .execute(params![self.number, prefix, number])?;
        Ok(())
    }

    /// Why a conditional statement matched no row: the record is gone, or it is another version.
    fn why_unchanged(&self, path: &str) -> RecordsError {
        match self.get(path) {
            Ok(stored) => RecordsError::Conflict {
                base: self.base.clone(),
                path: path.to_owned(),
                current: stored.record.content_hash,
            },
            Err(error) => error,
        }
    }

    /// Every column a write sets, in the order [`Self::stored_values`] gives them.
    fn stored_names(&self) -> Vec<String> {
        self.columns
            .fields()
            .map(|(name, _)| quoted(name))
            .chain(["_path", "_body", "_content_hash", "_size", "_modified", "_revision"].map(str::to_owned))
            .collect()
    }

    fn stored_values(&self, record: &Record, path: &str, modified: OffsetDateTime, revision: i64) -> Vec<SqlValue> {
        self.columns
            .fields()
            .map(|(name, _)| record.frontmatter.get(name).map_or(SqlValue::Null, sql_value))
            .chain([
                SqlValue::Text(path.to_owned()),
                SqlValue::Text(record.body.clone()),
                SqlValue::Text(<&str>::from(&record.content_hash).to_owned()),
                SqlValue::Integer(i64::try_from(record.size).unwrap_or(i64::MAX)),
                SqlValue::Text(time_text(modified)),
                SqlValue::Integer(revision),
            ])
            .collect()
    }

    /// A failure to store something at `path`: the path or the id taken by another record, or any other failure.
    fn write_error(&self, path: &str, source: rusqlite::Error) -> RecordsError {
        let taken = |column: &str| source.to_string().contains(&format!("{}.{column}", self.table));
        let (base, path) = (self.base.clone(), path.to_owned());
        match source.sqlite_error_code() {
            Some(ErrorCode::ConstraintViolation) if taken("_path") => RecordsError::DuplicatePath { base, path },
            Some(ErrorCode::ConstraintViolation) if taken(ID) => RecordsError::DuplicateId { base, path },
            _ => RecordsError::from(source),
        }
    }
}

/// The prefix and number of an id written as a key: letters and digits starting with a letter, a hyphen, and digits.
fn key_parts(id: &str) -> Option<(&str, i64)> {
    let (prefix, digits) = id.split_once('-')?;
    let keyed = prefix.starts_with(|first: char| first.is_ascii_alphabetic())
        && prefix.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && !digits.is_empty()
        && digits.bytes().all(|byte| byte.is_ascii_digit());
    keyed.then(|| digits.parse().ok().map(|number| (prefix, number)))?
}

#[cfg(test)]
#[path = "writes_test.rs"]
mod tests;
