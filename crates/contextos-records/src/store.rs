//! One base's records in one SQLite database, `records/<digest of the base's path>.sqlite` in the state directory.
//!
//! When SQLite is a base's primary store this file is the only copy of its records, so it is opened for durability
//! rather than speed: a rollback journal, which leaves one self-contained file between writes, and full syncing.
//! Writers are already serialised by the vault's write lock. A missing or damaged file is always reported, never
//! replaced.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use contextos_core::ContentHash;
use rusqlite::types::{Type, Value as SqlValue, ValueRef};
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, Row, params, params_from_iter};
use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::columns::ID;
use crate::exports;
use crate::{ColumnType, RecordColumns, RecordColumnsError, RecordsError};

/// The layout of the tables below, kept in `user_version`.
const LAYOUT: i64 = 1;
/// The folder under the state directory that holds every record database.
const FOLDER: &str = "records";
/// How long a statement waits for another process's lock.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// A record: where it sits in the vault, its frontmatter (`id` included), and its Markdown body.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// The vault-relative path the record has as a note, with `/` separators.
    pub path: String,
    pub frontmatter: Map<String, Value>,
    pub body: String,
    /// The hash of the record written out as a note, which is the text every reader of its path sees.
    pub content_hash: ContentHash,
    /// The length in bytes of that text.
    pub size: u64,
}

impl Record {
    fn require_id(&self) -> Result<(), RecordColumnsError> {
        match self.frontmatter.get(ID).and_then(Value::as_str) {
            Some(id) if !id.is_empty() => Ok(()),
            _ => Err(RecordColumnsError::RequiredField { name: ID.to_owned() }),
        }
    }
}

/// A record as the database holds it.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredRecord {
    pub record: Record,
    pub created: OffsetDateTime,
    pub modified: OffsetDateTime,
    /// Changes with every write to the record and is never reused within the database.
    pub revision: i64,
}

/// What a listing needs to know about a record, read without its fields or body.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordEntry {
    pub path: String,
    pub content_hash: ContentHash,
    pub size: u64,
    pub created: OffsetDateTime,
    pub modified: OffsetDateTime,
    pub revision: i64,
}

/// Which database to open: the state directory it lives under, the base it belongs to, and the declared columns.
#[derive(Clone, Debug)]
pub struct RecordDatabase {
    pub state_directory: PathBuf,
    /// The `.base` file's vault-relative path, with `/` separators.
    pub base: String,
    pub columns: RecordColumns,
}

impl RecordDatabase {
    fn file(&self) -> PathBuf {
        database_file(&self.state_directory, &self.base)
    }
}

/// Returns where the database of the base at `base` (vault-relative, with `/` separators) is kept under
/// `state_directory`, whether or not it exists.
#[must_use]
pub fn database_file(state_directory: &Path, base: &str) -> PathBuf {
    let digest = Sha256::digest(base.as_bytes());
    let mut name = String::with_capacity(71);
    for byte in digest {
        let _ = write!(name, "{byte:02x}");
    }
    name.push_str(".sqlite");
    state_directory.join(FOLDER).join(name)
}

/// Every record database in the state directory, none when it has never held one. Another process may have created
/// some of them.
///
/// # Errors
///
/// Returns the failure to read the folder that holds them.
pub fn database_files(state_directory: &Path) -> std::io::Result<BTreeSet<PathBuf>> {
    let entries = match std::fs::read_dir(state_directory.join(FOLDER)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error),
    };
    let mut files = BTreeSet::new();
    for entry in entries {
        let path = entry?.path();
        // A journal beside a database comes and goes with each write to it.
        if path.extension().is_some_and(|extension| extension == "sqlite") {
            files.insert(path);
        }
    }
    Ok(files)
}

/// An open record database.
#[derive(Debug)]
pub struct SqliteRecords {
    pub(crate) connection: Connection,
    pub(crate) base: String,
    columns: RecordColumns,
}

impl SqliteRecords {
    /// Creates the empty database of a base that has none.
    ///
    /// It is built beside its final name and renamed into place, so a crash never leaves a half-made database. The
    /// caller holds the vault's write lock.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::Exists`] when the base already has one, or a storage failure.
    pub fn create(database: RecordDatabase) -> Result<Self, RecordsError> {
        let file = database.file();
        let folder_failed = |source| RecordsError::Folder {
            base: database.base.clone(),
            source,
        };
        if file.try_exists().map_err(folder_failed)? {
            return Err(RecordsError::Exists { base: database.base });
        }
        std::fs::create_dir_all(database.state_directory.join(FOLDER)).map_err(folder_failed)?;
        let unfinished = file.with_extension("new");
        match std::fs::remove_file(&unfinished) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(folder_failed(error)),
            _ => {}
        }
        let connection = connect(&unfinished, OpenFlags::SQLITE_OPEN_CREATE)
            .map_err(|source| storage_error(&database.base, source))?;
        lay_out(&connection, &database).map_err(|source| storage_error(&database.base, source))?;
        connection
            .close()
            .map_err(|(_, source)| storage_error(&database.base, source))?;
        std::fs::rename(&unfinished, &file).map_err(folder_failed)?;
        Self::open(database)
    }

    /// Opens a base's database, adding any column its template has gained.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::Missing`] when there is none, [`RecordsError::ColumnChanged`] when the template no
    /// longer declares a stored column as it was, and otherwise why the file cannot be used.
    pub fn open(database: RecordDatabase) -> Result<Self, RecordsError> {
        let file = database.file();
        let RecordDatabase { base, columns, .. } = database;
        match file.try_exists() {
            Ok(true) => {}
            Ok(false) => return Err(RecordsError::Missing { base }),
            Err(source) => return Err(RecordsError::Folder { base, source }),
        }
        let failed = |source| storage_error(&base, source);
        let mut connection = connect(&file, OpenFlags::empty()).map_err(failed)?;
        let layout: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(failed)?;
        if layout != LAYOUT {
            return Err(RecordsError::Incompatible { base });
        }
        let owner: Option<String> = connection
            .query_row("SELECT base FROM owner", [], |row| row.get(0))
            .optional()
            .map_err(failed)?;
        if owner.as_deref() != Some(base.as_str()) {
            return Err(RecordsError::Incompatible { base });
        }
        add_new_columns(&mut connection, &base, &columns)?;
        Ok(Self {
            connection,
            base,
            columns,
        })
    }

    /// Returns the highest number any record has ever been stored under as `<prefix>-<number>`, compared without
    /// regard to case, or 0. Storing raises it in the same transaction and nothing lowers it, so the key after it has
    /// never been used, and a refused record spends none.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn last_key(&self, prefix: &str) -> Result<u64, RecordsError> {
        let last: Option<i64> = self
            .connection
            .query_row("SELECT last FROM counters WHERE prefix = ?", params![prefix], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|source| storage_error(&self.base, source))?;
        Ok(last.and_then(|last| u64::try_from(last).ok()).unwrap_or_default())
    }

    /// Removes the records at `paths`, all or none. A path holding no record is passed over.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn delete_paths(&mut self, paths: &[String]) -> Result<(), RecordsError> {
        let base = &self.base;
        let failed = |source| storage_error(base, source);
        let transaction = self.connection.transaction().map_err(failed)?;
        for path in paths {
            transaction
                .execute("DELETE FROM records WHERE _path = ?", params![path])
                .map_err(failed)?;
        }
        transaction.commit().map_err(failed)
    }

    /// Stores a new record.
    ///
    /// # Errors
    ///
    /// Refuses a record that does not fit the columns, or whose id or path is taken, storing nothing.
    pub fn insert(&mut self, record: &Record, now: OffsetDateTime) -> Result<(), RecordsError> {
        self.columns.check(&record.frontmatter)?;
        record.require_id()?;
        let mut names = self.stored_names();
        names.push("_created".to_owned());
        let mut values = self.stored_values(record, now);
        values.push(SqlValue::Text(time_text(now)));
        let slots = vec!["?"; names.len()].join(", ");
        let sql = format!("INSERT INTO records ({}) VALUES ({slots})", names.join(", "));
        self.write(record, &sql, values).map(|_| ())
    }

    /// Returns the record at `path`.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::NotFound`] when there is none.
    pub fn get(&self, path: &str) -> Result<StoredRecord, RecordsError> {
        let fields: Vec<String> = self.columns.fields().map(|(name, _)| quoted(name)).collect();
        let sql = format!(
            "SELECT {ENTRY}, _body, {} FROM records WHERE _path = ?",
            fields.join(", ")
        );
        self.connection
            .query_row(&sql, params![path], |row| self.read(row))
            .optional()
            .map_err(|source| storage_error(&self.base, source))?
            .ok_or_else(|| self.not_found(path))
    }

    /// Returns every record's entry, in path order.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn entries(&self) -> Result<Vec<RecordEntry>, RecordsError> {
        let read = || {
            self.connection
                .prepare(&format!("SELECT {ENTRY} FROM records ORDER BY _path COLLATE BINARY"))?
                .query_map([], read_entry)?
                .collect::<rusqlite::Result<Vec<_>>>()
        };
        read().map_err(|source| storage_error(&self.base, source))
    }

    /// Replaces the record at `record.path`.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::Conflict`] when the stored record is not the `expected` version, and refuses a record
    /// that does not fit the columns or takes another's id; either way nothing changes.
    pub fn update(&mut self, record: &Record, expected: &ContentHash, now: OffsetDateTime) -> Result<(), RecordsError> {
        self.columns.check(&record.frontmatter)?;
        record.require_id()?;
        let assignments: Vec<String> = self.stored_names().iter().map(|name| format!("{name} = ?")).collect();
        let sql = format!(
            "UPDATE records SET {} WHERE _path = ? AND _content_hash = ?",
            assignments.join(", ")
        );
        let mut values = self.stored_values(record, now);
        values.push(SqlValue::Text(record.path.clone()));
        values.push(SqlValue::Text(<&str>::from(expected).to_owned()));
        if self.write(record, &sql, values)? == 0 {
            return Err(self.why_unchanged(&record.path));
        }
        Ok(())
    }

    /// Removes the record at `path`.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::Conflict`] when the stored record is not the `expected` version, and
    /// [`RecordsError::NotFound`] when there is none.
    pub fn delete(&mut self, path: &str, expected: &ContentHash) -> Result<(), RecordsError> {
        let changed = self
            .connection
            .execute(
                "DELETE FROM records WHERE _path = ? AND _content_hash = ?",
                params![path, <&str>::from(expected)],
            )
            .map_err(|source| storage_error(&self.base, source))?;
        if changed == 0 {
            return Err(self.why_unchanged(path));
        }
        Ok(())
    }

    /// Moves the record at `from` to `to`, changing nothing else about it.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::NotFound`] when `from` holds none, and [`RecordsError::DuplicatePath`] when `to` holds
    /// another.
    pub fn move_record(&mut self, from: &str, to: &str) -> Result<(), RecordsError> {
        let base = &self.base;
        let failed = |source| storage_error(base, source);
        let transaction = self.connection.transaction().map_err(failed)?;
        let changed = transaction
            .execute("UPDATE records SET _path = ? WHERE _path = ?", params![to, from])
            .map_err(|source| write_error(base, to, source))?;
        if changed == 0 {
            drop(transaction);
            return Err(self.not_found(from));
        }
        exports::move_row(&transaction, from, to).map_err(failed)?;
        transaction.commit().map_err(failed)
    }

    /// Moves every record below the folder `from` to the same place below `to`, all or none, returning how many.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::DuplicatePath`] when a record already holds one of the new paths.
    pub fn move_folder(&mut self, from: &str, to: &str) -> Result<usize, RecordsError> {
        let below = format!("{from}/");
        let moved: Vec<String> = self
            .entries()?
            .into_iter()
            .map(|entry| entry.path)
            .filter(|path| path.starts_with(&below))
            .collect();
        let noted = self.paths_below(from)?;
        let transaction = self
            .connection
            .transaction()
            .map_err(|source| storage_error(&self.base, source))?;
        for path in &moved {
            let target = format!("{to}/{}", &path[below.len()..]);
            transaction
                .execute("UPDATE records SET _path = ? WHERE _path = ?", params![target, path])
                .map_err(|source| write_error(&self.base, &target, source))?;
        }
        // Notes left without records lie in the folder too, and their rows go where the folder takes them.
        for path in &noted {
            let target = format!("{to}/{}", &path[below.len()..]);
            exports::move_row(&transaction, path, &target).map_err(|source| storage_error(&self.base, source))?;
        }
        transaction
            .commit()
            .map_err(|source| storage_error(&self.base, source))?;
        Ok(moved.len())
    }

    /// Runs a statement that stores `record`, with its next revision, in one transaction.
    fn write(&mut self, record: &Record, sql: &str, values: Vec<SqlValue>) -> Result<usize, RecordsError> {
        let base = &self.base;
        let failed = |source| write_error(base, &record.path, source);
        let transaction = self.connection.transaction().map_err(failed)?;
        // Taken from the database rather than the record, so a deleted and recreated record never repeats one.
        transaction
            .execute("UPDATE owner SET revision = revision + 1", [])
            .map_err(failed)?;
        let changed = transaction.execute(sql, params_from_iter(values)).map_err(failed)?;
        transaction
            .execute(
                "UPDATE records SET _revision = (SELECT revision FROM owner) WHERE _path = ? AND _content_hash = ?",
                params![record.path, <&str>::from(&record.content_hash)],
            )
            .map_err(failed)?;
        if changed == 0 {
            return Ok(0);
        }
        if let Some((prefix, number)) = record.frontmatter.get(ID).and_then(Value::as_str).and_then(key_parts) {
            transaction
                .execute(
                    "INSERT INTO counters (prefix, last) VALUES (?, ?) \
                     ON CONFLICT (prefix) DO UPDATE SET last = max(last, excluded.last)",
                    params![prefix, number],
                )
                .map_err(failed)?;
        }
        transaction.commit().map_err(failed)?;
        Ok(changed)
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

    fn not_found(&self, path: &str) -> RecordsError {
        RecordsError::NotFound {
            base: self.base.clone(),
            path: path.to_owned(),
        }
    }

    /// Every column a write sets, in the order [`Self::stored_values`] gives them.
    fn stored_names(&self) -> Vec<String> {
        self.columns
            .fields()
            .map(|(name, _)| quoted(name))
            .chain(["_path", "_body", "_content_hash", "_size", "_modified"].map(str::to_owned))
            .collect()
    }

    fn stored_values(&self, record: &Record, now: OffsetDateTime) -> Vec<SqlValue> {
        self.columns
            .fields()
            .map(|(name, _)| record.frontmatter.get(name).map_or(SqlValue::Null, sql_value))
            .chain([
                SqlValue::Text(record.path.clone()),
                SqlValue::Text(record.body.clone()),
                SqlValue::Text(<&str>::from(&record.content_hash).to_owned()),
                SqlValue::Integer(i64::try_from(record.size).unwrap_or(i64::MAX)),
                SqlValue::Text(time_text(now)),
            ])
            .collect()
    }

    fn read(&self, row: &Row<'_>) -> rusqlite::Result<StoredRecord> {
        let RecordEntry {
            path,
            content_hash,
            size,
            created,
            modified,
            revision,
        } = read_entry(row)?;
        let mut frontmatter = Map::new();
        for (index, (name, column_type)) in self.columns.fields().enumerate() {
            if let Some(value) = json_value(row, index + ENTRY_COLUMNS + 1, column_type)? {
                frontmatter.insert(name.to_owned(), value);
            }
        }
        Ok(StoredRecord {
            record: Record {
                path,
                frontmatter,
                body: row.get(ENTRY_COLUMNS)?,
                content_hash,
                size,
            },
            created,
            modified,
            revision,
        })
    }
}

/// The columns [`read_entry`] reads, in its order.
const ENTRY: &str = "_path, _content_hash, _size, _created, _modified, _revision";
/// How many columns [`ENTRY`] names.
const ENTRY_COLUMNS: usize = 6;

fn read_entry(row: &Row<'_>) -> rusqlite::Result<RecordEntry> {
    let hash: String = row.get(1)?;
    let unreadable = |index: usize, error: Box<dyn std::error::Error + Send + Sync>| {
        rusqlite::Error::FromSqlConversionFailure(index, Type::Text, error)
    };
    let time = |index: usize| -> rusqlite::Result<OffsetDateTime> {
        let text: String = row.get(index)?;
        OffsetDateTime::parse(&text, &Rfc3339).map_err(|error| unreadable(index, Box::new(error)))
    };
    Ok(RecordEntry {
        path: row.get(0)?,
        content_hash: ContentHash::try_from(hash).map_err(|error| unreadable(1, Box::new(error)))?,
        size: u64::try_from(row.get::<_, i64>(2)?).unwrap_or_default(),
        created: time(3)?,
        modified: time(4)?,
        revision: row.get(5)?,
    })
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

/// A moment as text, keeping its offset and every fraction of a second.
pub(crate) fn time_text(moment: OffsetDateTime) -> String {
    moment.format(&Rfc3339).unwrap_or_else(|_| moment.to_string())
}

fn connect(file: &Path, extra: OpenFlags) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | extra;
    let connection = Connection::open_with_flags(file, flags)?;
    connection.busy_timeout(BUSY_TIMEOUT)?;
    connection.pragma_update(None, "journal_mode", "DELETE")?;
    connection.pragma_update(None, "synchronous", "EXTRA")?;
    Ok(connection)
}

/// Creates the tables. Internal columns start with an underscore, which no declared column can.
fn lay_out(connection: &Connection, database: &RecordDatabase) -> rusqlite::Result<()> {
    let fields: Vec<String> = database
        .columns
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
    connection.execute_batch(&format!(
        "BEGIN;
         CREATE TABLE owner (base TEXT NOT NULL, revision INTEGER NOT NULL) STRICT;
         CREATE TABLE counters (prefix TEXT NOT NULL PRIMARY KEY COLLATE NOCASE, last INTEGER NOT NULL) STRICT;
         CREATE TABLE declared (name TEXT NOT NULL PRIMARY KEY, type TEXT NOT NULL) STRICT;
         CREATE TABLE records (_path TEXT NOT NULL PRIMARY KEY COLLATE NOCASE, {}, _body TEXT NOT NULL, \
             _content_hash TEXT NOT NULL, _size INTEGER NOT NULL, _created TEXT NOT NULL, _modified TEXT NOT NULL, \
             _revision INTEGER NOT NULL DEFAULT 0) STRICT;
         {}",
        fields.join(", "),
        exports::TABLE
    ))?;
    connection.execute(
        "INSERT INTO owner (base, revision) VALUES (?, 0)",
        params![database.base],
    )?;
    for column in database.columns.columns() {
        declare(connection, column.name(), column.column_type())?;
    }
    connection.pragma_update(None, "user_version", LAYOUT)?;
    connection.execute_batch("COMMIT")
}

fn declare(connection: &Connection, name: &str, column_type: ColumnType) -> rusqlite::Result<()> {
    connection
        .execute(
            "INSERT INTO declared (name, type) VALUES (?, ?)",
            params![name, column_type.name()],
        )
        .map(|_| ())
}

/// Adds the columns the template has gained since the database was last opened. A column it lost, or gave another
/// type, is refused instead: carrying on would hide or misread the values stored in it.
fn add_new_columns(connection: &mut Connection, base: &str, columns: &RecordColumns) -> Result<(), RecordsError> {
    let failed = |source| storage_error(base, source);
    let stored = |connection: &Connection| {
        connection
            .prepare("SELECT name, type FROM declared")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<BTreeMap<String, String>>>()
    };
    let transaction = connection.transaction().map_err(failed)?;
    let held = stored(&transaction).map_err(failed)?;
    for (name, held_type) in &held {
        let unchanged = columns
            .columns()
            .iter()
            .any(|column| column.name() == name && column.column_type().name() == held_type);
        if !unchanged {
            return Err(RecordsError::ColumnChanged {
                base: base.to_owned(),
                name: name.clone(),
            });
        }
    }
    for column in columns
        .columns()
        .iter()
        .filter(|column| !held.contains_key(column.name()))
    {
        transaction
            .execute_batch(&format!(
                "ALTER TABLE records ADD COLUMN {} {}",
                quoted(column.name()),
                sql_type(column.column_type())
            ))
            .and_then(|()| declare(&transaction, column.name(), column.column_type()))
            .map_err(failed)?;
    }
    transaction.commit().map_err(failed)
}

/// A column's name as an SQL identifier. Declared names are validated to letters, digits, underscores, and hyphens,
/// so none can hold a quote.
fn quoted(name: &str) -> String {
    format!("\"{name}\"")
}

/// `ANY` in a strict table keeps a number exactly as it was bound, so `2` and `2.0` stay apart.
const fn sql_type(column_type: ColumnType) -> &'static str {
    match column_type {
        ColumnType::Text | ColumnType::Date | ColumnType::DateTime | ColumnType::List => "TEXT",
        ColumnType::Integer | ColumnType::Boolean => "INTEGER",
        ColumnType::Number => "ANY",
    }
}

/// A checked field as SQLite stores it: a list as its JSON text, a boolean as 0 or 1.
fn sql_value(value: &Value) -> SqlValue {
    match value {
        Value::Null => SqlValue::Null,
        Value::Bool(value) => SqlValue::Integer(i64::from(*value)),
        Value::Number(number) => match (number.as_i64(), number.as_f64()) {
            (Some(whole), _) => SqlValue::Integer(whole),
            (None, Some(fraction)) => SqlValue::Real(fraction),
            (None, None) => SqlValue::Null,
        },
        Value::String(text) => SqlValue::Text(text.clone()),
        Value::Array(_) | Value::Object(_) => SqlValue::Text(value.to_string()),
    }
}

/// A stored field as frontmatter, or `None` when it is unset.
fn json_value(row: &Row<'_>, index: usize, column_type: ColumnType) -> rusqlite::Result<Option<Value>> {
    let stored = row.get_ref(index)?;
    let mismatch = || rusqlite::Error::InvalidColumnType(index, column_type.name().to_owned(), stored.data_type());
    let value = match (column_type, stored) {
        (_, ValueRef::Null) => return Ok(None),
        (ColumnType::Boolean, ValueRef::Integer(value)) => Value::Bool(value != 0),
        (ColumnType::Integer | ColumnType::Number, ValueRef::Integer(value)) => Value::from(value),
        (ColumnType::Number, ValueRef::Real(value)) => Value::Number(Number::from_f64(value).ok_or_else(mismatch)?),
        (ColumnType::List, ValueRef::Text(text)) => serde_json::from_slice(text).map_err(|_| mismatch())?,
        (ColumnType::Text | ColumnType::Date | ColumnType::DateTime, ValueRef::Text(_)) => {
            Value::String(row.get(index)?)
        }
        _ => return Err(mismatch()),
    };
    Ok(Some(value))
}

/// A failure to store something at `path`: the path or the id taken by another record, or any other storage failure.
fn write_error(base: &str, path: &str, source: rusqlite::Error) -> RecordsError {
    let taken = |column: &str| source.to_string().contains(&format!("records.{column}"));
    let (base_name, path) = (base.to_owned(), path.to_owned());
    match source.sqlite_error_code() {
        Some(ErrorCode::ConstraintViolation) if taken("_path") => RecordsError::DuplicatePath { base: base_name, path },
        Some(ErrorCode::ConstraintViolation) if taken(ID) => RecordsError::DuplicateId { base: base_name, path },
        _ => storage_error(base, source),
    }
}

pub(crate) fn storage_error(base: &str, source: rusqlite::Error) -> RecordsError {
    let base = base.to_owned();
    match source.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => RecordsError::Busy { base },
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => RecordsError::Damaged { base },
        _ => RecordsError::Storage { base, source },
    }
}

#[cfg(test)]
#[path = "store_test.rs"]
mod tests;
