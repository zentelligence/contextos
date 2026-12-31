//! What the tests of several modules share: a base of readings, its records, and the database that holds them.

use std::error::Error;
use std::io::{Seek as _, SeekFrom, Write as _};
use std::path::Path;

use contextos_core::ContentHash;
use rusqlite::params;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::macros::datetime;

use crate::{
    Access, BaseId, BaseLocation, BaseRecords, BaseRole, BaseSummary, NewBase, NewBaseId, Record, RecordColumns,
    RecordsError, VaultDatabase, database_file,
};

pub(crate) type TestResult = Result<(), Box<dyn Error>>;

pub(crate) const T0: OffsetDateTime = datetime!(2026-12-29 10:00 +11);
pub(crate) const T1: OffsetDateTime = datetime!(2026-12-29 10:05 +11);

pub(crate) const READINGS: &str = "memory/readings.base";

/// A fixture is always a JSON object literal; anything else yields an empty map, which the calling test's own
/// assertions then fail on.
pub(crate) fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

pub(crate) fn columns(declared: &Value) -> Result<RecordColumns, Box<dyn Error>> {
    Ok(RecordColumns::try_from(&object(json!({"columns": declared})))?)
}

/// The columns of the base of readings, one of every type.
pub(crate) fn reading_columns() -> Result<RecordColumns, Box<dyn Error>> {
    columns(&json!({
        "state": {"type": "text", "required": true},
        "count": {"type": "integer"},
        "ratio": {"type": "number"},
        "open": {"type": "boolean"},
        "due": {"type": "date"},
        "depends-on": {"type": "list"},
    }))
}

pub(crate) fn base_id(path: &str) -> BaseId {
    BaseId::from(NewBaseId { base: path, at: T0 })
}

/// Where the base at `path` is, its records being in the folder of its name.
pub(crate) fn location(path: &str) -> BaseLocation {
    BaseLocation {
        path: path.to_owned(),
        folder: path.trim_end_matches(".base").to_owned(),
        includes_subfolders: true,
    }
}

/// Registers the base at `path`, returning its id.
pub(crate) fn register(
    database: &mut VaultDatabase,
    path: &str,
    columns: &RecordColumns,
    role: BaseRole,
) -> Result<BaseId, RecordsError> {
    let id = base_id(path);
    database.register(NewBase {
        id: &id,
        location: &location(path),
        role,
        columns,
    })?;
    Ok(id)
}

/// A vault database holding the primary base of readings.
pub(crate) struct Readings {
    pub(crate) directory: tempfile::TempDir,
    pub(crate) database: VaultDatabase,
    pub(crate) id: BaseId,
    pub(crate) columns: RecordColumns,
}

impl Readings {
    pub(crate) fn new() -> Result<Self, Box<dyn Error>> {
        Self::declaring(reading_columns()?)
    }

    pub(crate) fn declaring(columns: RecordColumns) -> Result<Self, Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let mut database = VaultDatabase::open_or_create(directory.path())?;
        let id = register(&mut database, READINGS, &columns, BaseRole::Primary)?;
        Ok(Self {
            directory,
            database,
            id,
            columns,
        })
    }

    /// As [`Self::new`], with the whole vault as the base's folder, for records placed anywhere in it.
    pub(crate) fn at_root() -> Result<Self, Box<dyn Error>> {
        let mut readings = Self::new()?;
        let root = BaseLocation {
            folder: String::new(),
            ..location(READINGS)
        };
        readings.database.relocate(&readings.id, &root)?;
        Ok(readings)
    }

    pub(crate) fn records(&mut self) -> Result<BaseRecords<'_>, RecordsError> {
        self.database.records_of(&self.id, &self.columns)
    }

    /// Closes the database, as a rebuild needs on Windows, which replaces no file that is open. What is left finds it
    /// again.
    pub(crate) fn closed(self) -> Result<Closed, RecordsError> {
        self.database.close()?;
        Ok(Closed {
            directory: self.directory,
            id: self.id,
            columns: self.columns,
        })
    }

    /// Another connection to the same database, as another process has.
    pub(crate) fn again(&self) -> Result<VaultDatabase, RecordsError> {
        open(self.directory.path())
    }
}

/// [`Readings`] whose database is open nowhere.
pub(crate) struct Closed {
    pub(crate) directory: tempfile::TempDir,
    pub(crate) id: BaseId,
    pub(crate) columns: RecordColumns,
}

impl Closed {
    pub(crate) fn again(&self) -> Result<VaultDatabase, RecordsError> {
        open(self.directory.path())
    }
}

pub(crate) fn open(directory: &Path) -> Result<VaultDatabase, RecordsError> {
    VaultDatabase::open(directory, Access::Change)
}

pub(crate) fn path_of(id: &str) -> String {
    format!("memory/readings/2026/{}.md", id.to_lowercase())
}

/// A distinct, well-formed hash per piece of text, standing in for the hash of the record as a reader sees it.
pub(crate) fn hash_of(text: &str) -> ContentHash {
    ContentHash::from(<[u8; 32]>::from(Sha256::digest(text.as_bytes())))
}

pub(crate) fn reading(id: &str, state: &str) -> Record {
    Record {
        path: path_of(id),
        frontmatter: object(json!({"id": id, "title": format!("Reading {id}"), "state": state})),
        body: format!("Body of {id}\n"),
        content_hash: hash_of(&format!("{id} {state}")),
        size: 64,
    }
}

/// A reading placed at `path` rather than the path its id gives.
pub(crate) fn reading_at(path: &str, id: &str) -> Record {
    Record {
        path: path.to_owned(),
        ..reading(id, "next")
    }
}

pub(crate) fn code<T>(result: Result<T, RecordsError>) -> Option<&'static str> {
    result.err().map(|error| error.code())
}

/// Overwrites the first page of `table` with bytes that are no page.
pub(crate) fn damage(database: &VaultDatabase, state: &Path, table: &str) -> TestResult {
    let size: i64 = database
        .connection
        .pragma_query_value(None, "page_size", |row| row.get(0))?;
    let root: i64 = database.connection.query_row(
        "SELECT rootpage FROM sqlite_schema WHERE name = ?",
        params![table],
        |row| row.get(0),
    )?;
    let mut file = std::fs::OpenOptions::new().write(true).open(database_file(state))?;
    file.seek(SeekFrom::Start(u64::try_from((root - 1) * size)?))?;
    file.write_all(&vec![0xA5; usize::try_from(size)?])?;
    file.sync_all()?;
    Ok(())
}

/// Every registered base, in path order, with what it holds.
pub(crate) fn bases(database: &VaultDatabase) -> Result<Vec<BaseSummary>, RecordsError> {
    Ok(crate::register::summaries(&database.connection)?)
}
