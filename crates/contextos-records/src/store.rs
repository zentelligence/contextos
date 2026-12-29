//! One base's records in one SQLite database, `records/<database id>.sqlite` in the state directory.
//!
//! When SQLite is a base's primary store this file is the only copy of its records, so it is opened for durability
//! rather than speed: a rollback journal, which leaves one self-contained file between writes, and full syncing.
//! Writers are already serialised by the vault's write lock. A missing or damaged file is always reported, never
//! replaced.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use contextos_core::ContentHash;
use rusqlite::types::{Type, Value as SqlValue, ValueRef};
use rusqlite::{
    Connection, ErrorCode, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior, params,
    params_from_iter,
};
use serde_json::{Map, Number, Value};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::columns::ID;
use crate::condition::is_no_database;
use crate::exports;
use crate::identity::{DatabaseId, DatabaseRole, FOLDER, Owner, database_file};
use crate::patience;
use crate::{ColumnType, HostFiles, PlacesFiles, RecordColumns, RecordColumnsError, RecordsError};

/// The layout of the tables below, kept in `user_version`.
pub(crate) const LAYOUT: i64 = 2;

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

/// Whether a database is opened to be changed or only to be looked at.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Access {
    /// Read and write, playing back whatever a process that died left unfinished.
    #[default]
    Change,
    /// Read only, leaving every byte of the database and beside it as it was.
    Look,
}

/// Which database to open: the state directory it lives under, its id, the base asking for it, and the declared
/// columns. Whether the database is that base's to use is for the caller to settle from its [`Owner`].
#[derive(Clone, Debug)]
pub struct RecordDatabase {
    pub state_directory: PathBuf,
    pub id: DatabaseId,
    /// The base's `.base` file and records folder, which a new database records as its owner.
    pub owner: Owner,
    pub columns: RecordColumns,
    /// What a new database is made as. An existing one keeps the role it records.
    pub role: DatabaseRole,
}

impl RecordDatabase {
    fn file(&self) -> PathBuf {
        database_file(&self.state_directory, &self.id)
    }
}

/// An open record database.
#[derive(Debug)]
pub struct SqliteRecords {
    pub(crate) connection: Connection,
    pub(crate) base: String,
    columns: RecordColumns,
    file: PathBuf,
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
            base: database.owner.base.clone(),
            source,
        };
        if file.try_exists().map_err(folder_failed)? {
            return Err(RecordsError::Exists {
                base: database.owner.base,
            });
        }
        Self::build(database)
    }

    /// Builds an empty database beside its final name and renames it there.
    pub(crate) fn build(database: RecordDatabase) -> Result<Self, RecordsError> {
        Self::build_with(database, &HostFiles)
    }

    fn build_with(database: RecordDatabase, files: &dyn PlacesFiles) -> Result<Self, RecordsError> {
        let file = database.file();
        let folder_failed = |source| RecordsError::Folder {
            base: database.owner.base.clone(),
            source,
        };
        let folder = database.state_directory.join(FOLDER);
        let new_folder = !folder.try_exists().map_err(folder_failed)?;
        std::fs::create_dir_all(&folder).map_err(folder_failed)?;
        let unfinished = file.with_extension("new");
        match std::fs::remove_file(&unfinished) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(folder_failed(error)),
            _ => {}
        }
        let failed = |source| storage_error(&database.owner.base, source);
        let connection = connect(&unfinished, OpenFlags::SQLITE_OPEN_CREATE).map_err(failed)?;
        lay_out(&connection, &database).map_err(failed)?;
        connection.close().map_err(|(_, source)| failed(source))?;
        files.rename(&unfinished, &file).map_err(folder_failed)?;
        // A sidecar goes on to name this database, so its name, and that of a folder made for it, must outlast a loss
        // of power.
        let settled = files.settle(&folder).and_then(|()| {
            if new_folder {
                files.settle(&database.state_directory)
            } else {
                Ok(())
            }
        });
        settled.map_err(|source| RecordsError::Place {
            base: database.owner.base.clone(),
            source,
        })?;
        Self::open(database)
    }

    /// Opens a database, changing nothing in its layout. A column the template has gained reads as unset until a write
    /// adds it, so a column misspelt in the template can still be put right.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::Missing`] when there is none, [`RecordsError::ColumnChanged`] when the template no
    /// longer declares a stored column as it was, and otherwise why the file cannot be used.
    pub fn open(database: RecordDatabase) -> Result<Self, RecordsError> {
        Self::open_as(Access::Change, database)
    }

    /// As [`Self::open`], on a connection that can write only when `access` asks for one.
    ///
    /// # Errors
    ///
    /// As [`Self::open`], and [`RecordsError::Interrupted`] for a connection that only looks at a database whose
    /// journal is still to be played back.
    pub fn open_as(access: Access, database: RecordDatabase) -> Result<Self, RecordsError> {
        let file = database.file();
        let RecordDatabase { owner, columns, .. } = database;
        let base = owner.base;
        match file.try_exists() {
            Ok(true) => {}
            Ok(false) => return Err(RecordsError::Missing { base }),
            Err(source) => return Err(RecordsError::Folder { base, source }),
        }
        let connection = connect_as(access, &file, &base)?;
        held_columns(&connection, &base, &columns)?;
        Ok(Self {
            connection,
            base,
            columns,
            file,
        })
    }

    /// Runs `operation`, waiting for a locked database only if it was not found locked a moment ago. `is_busy` tells
    /// the failure of one that still is.
    ///
    /// # Errors
    ///
    /// Returns the operation's failure.
    pub fn patiently<T, E>(
        &mut self,
        operation: impl FnOnce(&mut Self) -> Result<T, E>,
        is_busy: impl FnOnce(&E) -> bool,
    ) -> Result<T, E> {
        // A wait that cannot be set leaves the one there was, which is only longer or shorter.
        let _ = self.connection.busy_timeout(patience::wait_for(&self.file));
        let result = operation(self);
        match &result {
            Ok(_) => patience::asked(&self.file, false),
            Err(error) if is_busy(error) => patience::asked(&self.file, true),
            Err(_) => {}
        }
        result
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
        self.insert_dated(record, now, now)
    }

    fn insert_dated(
        &mut self,
        record: &Record,
        created: OffsetDateTime,
        modified: OffsetDateTime,
    ) -> Result<(), RecordsError> {
        let (sql, values) = self.insertion(record, created, modified)?;
        self.write(record, &sql, values).map(|_| ())
    }

    /// The statement that stores a new record, once it is known to fit.
    pub(crate) fn insertion(
        &self,
        record: &Record,
        created: OffsetDateTime,
        modified: OffsetDateTime,
    ) -> Result<(String, Vec<SqlValue>), RecordsError> {
        self.columns.check(&record.frontmatter)?;
        record.require_id()?;
        let mut names = self.stored_names();
        names.push("_created".to_owned());
        let mut values = self.stored_values(record, modified);
        values.push(SqlValue::Text(time_text(created)));
        let slots = vec!["?"; names.len()].join(", ");
        let sql = format!("INSERT INTO records ({}) VALUES ({slots})", names.join(", "));
        Ok((sql, values))
    }

    /// Returns the record at `path`.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::NotFound`] when there is none.
    pub fn get(&self, path: &str) -> Result<StoredRecord, RecordsError> {
        // Every column there is, found by name, since a declared one may not have been added yet.
        let sql = format!("SELECT {ENTRY}, * FROM records WHERE _path = ?");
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

    /// Runs a statement that stores `record`, in one transaction with any column it needs.
    fn write(&mut self, record: &Record, sql: &str, values: Vec<SqlValue>) -> Result<usize, RecordsError> {
        let base = &self.base;
        let failed = |source| write_error(base, &record.path, source);
        let transaction = self.writing()?;
        add_new_columns(&transaction, base, &self.columns)?;
        let changed = store(&transaction, record, sql, values).map_err(failed)?;
        // A statement that matched no record leaves the database as it was.
        if changed > 0 {
            transaction.commit().map_err(failed)?;
        }
        Ok(changed)
    }

    /// Starts a transaction that holds the write lock from the start, so that what it reads is what it writes over. The
    /// connection is not borrowed mutably, so the columns can be asked while it lasts; every caller holds `&mut self`.
    pub(crate) fn writing(&self) -> Result<Transaction<'_>, RecordsError> {
        Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)
            .map_err(|source| storage_error(&self.base, source))
    }

    /// Adds, within `transaction`, the columns the template declares and the database lacks.
    pub(crate) fn add_columns(&self, transaction: &Transaction<'_>) -> Result<(), RecordsError> {
        add_new_columns(transaction, &self.base, &self.columns)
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
        for (name, column_type) in self.columns.fields() {
            let Ok(index) = row.as_ref().column_index(name) else {
                continue;
            };
            if let Some(value) = json_value(row, index, column_type)? {
                frontmatter.insert(name.to_owned(), value);
            }
        }
        Ok(StoredRecord {
            record: Record {
                path,
                frontmatter,
                body: row.get("_body")?,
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
    connection.busy_timeout(patience::wait_for(file))?;
    connection.pragma_update(None, "journal_mode", "DELETE")?;
    connection.pragma_update(None, "synchronous", "EXTRA")?;
    // macOS otherwise leaves a flushed commit in the drive's own cache. Elsewhere this changes nothing.
    connection.pragma_update(None, "fullfsync", "ON")?;
    Ok(connection)
}

/// Connects without the means to write, so that nothing is played back, converted, or created.
fn connect_to_look(file: &Path) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = Connection::open_with_flags(file, flags)?;
    connection.busy_timeout(patience::wait_for(file))?;
    Ok(connection)
}

/// Connects to a database that is there, refusing one laid out in a way this server does not know.
pub(crate) fn connect_existing(file: &Path, base: &str) -> Result<Connection, RecordsError> {
    connect_as(Access::Change, file, base)
}

/// As [`connect_existing`], on a connection that can write only when `access` asks for one.
pub(crate) fn connect_as(access: Access, file: &Path, base: &str) -> Result<Connection, RecordsError> {
    let failed = |source| match source {
        // A connection that cannot write is refused a database whose journal is still to be played back.
        rusqlite::Error::SqliteFailure(error, _) if access == Access::Look && error.code == ErrorCode::ReadOnly => {
            RecordsError::Interrupted { base: base.to_owned() }
        }
        source => storage_error(base, source),
    };
    if is_no_database(file) {
        return Err(RecordsError::Damaged { base: base.to_owned() });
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
        return Err(RecordsError::Incompatible { base: base.to_owned() });
    }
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
    // Paths are unique without regard to case, but a note's row is matched to its record exactly, which the primary
    // key's index cannot answer, hence the second index on them.
    connection.execute_batch(&format!(
        "BEGIN;
         CREATE TABLE owner (base TEXT NOT NULL, folder TEXT NOT NULL, subfolders INTEGER NOT NULL, \
             revision INTEGER NOT NULL, role TEXT NOT NULL) STRICT;
         CREATE TABLE counters (prefix TEXT NOT NULL PRIMARY KEY COLLATE NOCASE, last INTEGER NOT NULL) STRICT;
         CREATE TABLE declared (name TEXT NOT NULL PRIMARY KEY, type TEXT NOT NULL) STRICT;
         CREATE TABLE records (_path TEXT NOT NULL PRIMARY KEY COLLATE NOCASE, {}, _body TEXT NOT NULL, \
             _content_hash TEXT NOT NULL, _size INTEGER NOT NULL, _created TEXT NOT NULL, _modified TEXT NOT NULL, \
             _revision INTEGER NOT NULL DEFAULT 0) STRICT;
         CREATE INDEX records_path_exact ON records (_path COLLATE BINARY);
         {}",
        fields.join(", "),
        exports::TABLE
    ))?;
    connection.execute(
        "INSERT INTO owner (base, folder, subfolders, revision, role) VALUES (?, ?, ?, 0, ?)",
        params![
            database.owner.base,
            database.owner.folder,
            database.owner.includes_subfolders,
            database.role
        ],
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

/// Returns the columns the database has, refusing when the template no longer declares one of them as it was: carrying
/// on would hide or misread the values stored in it.
fn held_columns(
    connection: &Connection,
    base: &str,
    columns: &RecordColumns,
) -> Result<BTreeSet<String>, RecordsError> {
    let read = || {
        connection
            .prepare("SELECT name, type FROM declared")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<BTreeMap<String, String>>>()
    };
    let held = read().map_err(|source| storage_error(base, source))?;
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
    Ok(held.into_keys().collect())
}

/// Adds the columns the template has gained, in the transaction that is about to write to them.
fn add_new_columns(transaction: &Transaction<'_>, base: &str, columns: &RecordColumns) -> Result<(), RecordsError> {
    let held = held_columns(transaction, base, columns)?;
    for column in columns.columns().iter().filter(|column| !held.contains(column.name())) {
        transaction
            .execute_batch(&format!(
                "ALTER TABLE records ADD COLUMN {} {}",
                quoted(column.name()),
                sql_type(column.column_type())
            ))
            .and_then(|()| declare(transaction, column.name(), column.column_type()))
            .map_err(|source| storage_error(base, source))?;
    }
    Ok(())
}

/// Runs a statement that stores `record`, giving it the next revision and counting its key, and returns how many records
/// the statement matched.
pub(crate) fn store(
    connection: &Connection,
    record: &Record,
    sql: &str,
    values: Vec<SqlValue>,
) -> rusqlite::Result<usize> {
    // Taken from the database rather than the record, so a deleted and recreated record never repeats one.
    connection.execute("UPDATE owner SET revision = revision + 1", [])?;
    let changed = connection.execute(sql, params_from_iter(values))?;
    connection.execute(
        "UPDATE records SET _revision = (SELECT revision FROM owner) WHERE _path = ? AND _content_hash = ?",
        params![record.path, <&str>::from(&record.content_hash)],
    )?;
    if changed > 0
        && let Some((prefix, number)) = record.frontmatter.get(ID).and_then(Value::as_str).and_then(key_parts)
    {
        raise(connection, prefix, number)?;
    }
    Ok(changed)
}

/// Counts `number` as used under `prefix`, writing nothing when a number that high already is.
pub(crate) fn raise(connection: &Connection, prefix: &str, number: i64) -> rusqlite::Result<()> {
    connection
        .execute(
            "INSERT INTO counters (prefix, last) VALUES (?, ?) \
             ON CONFLICT (prefix) DO UPDATE SET last = excluded.last WHERE excluded.last > last",
            params![prefix, number],
        )
        .map(|_| ())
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
pub(crate) fn write_error(base: &str, path: &str, source: rusqlite::Error) -> RecordsError {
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

/// The record at exactly one path. The first comparison is the one the index on `_path` answers.
const AT_PATH: &str = "SELECT _path COLLATE BINARY FROM records WHERE _path = ?1 AND _path = ?1 COLLATE BINARY";
/// The records from `?1`, a folder with its `/`, up to `?2`, the first text past everything it starts.
const BELOW_FOLDER: &str = "SELECT _path COLLATE BINARY FROM records WHERE _path >= ?1 AND _path < ?2 \
     AND substr(_path, 1, length(?1)) = ?1 COLLATE BINARY";

impl SqliteRecords {
    /// Returns the paths of the records at `path`, below it, or at a folder it would lie in, without reading any
    /// other. Paths are compared exactly; the empty path is the vault root, which every record lies below.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn paths_around(&self, path: &str) -> Result<Vec<String>, RecordsError> {
        // The path itself and each folder above it, where a record would stand in the way.
        let mut found = Vec::new();
        for (end, _) in path.match_indices('/').chain([(path.len(), "")]) {
            found.extend(self.text_column(AT_PATH, params![&path[..end]])?);
        }
        found.extend(if path.is_empty() {
            self.text_column("SELECT _path COLLATE BINARY FROM records", params![])?
        } else {
            // `0` follows `/`, so the range is exactly what the folder starts.
            self.text_column(BELOW_FOLDER, params![format!("{path}/"), format!("{path}0")])?
        });
        Ok(found)
    }

    fn text_column(&self, sql: &str, values: impl rusqlite::Params) -> Result<Vec<String>, RecordsError> {
        let read = || {
            self.connection
                .prepare(sql)?
                .query_map(values, |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()
        };
        read().map_err(|source| storage_error(&self.base, source))
    }
}

#[cfg(test)]
#[path = "store_test.rs"]
mod tests;
