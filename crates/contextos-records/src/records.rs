//! One base's records: its own table, and its own rows of the shared tables. Every statement here names one of the two
//! by the base's number, so no path, prefix, or column name can reach another base's.

use std::collections::{BTreeMap, BTreeSet};

use contextos_core::ContentHash;
use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, Params, Row, Statement, params};
use serde_json::{Map, Value};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::layout::records_table;
use crate::relative::{Folder, Reach, reading};
use crate::values::json_value;
use crate::{ColumnType, RecordColumns, RecordsError};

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

/// A record as the database holds it.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredRecord {
    pub record: Record,
    pub created: OffsetDateTime,
    pub modified: OffsetDateTime,
    /// Changes with every write to the record and is never reused within the base.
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

/// The records of one base, borrowed from the open database.
#[derive(Debug)]
pub struct BaseRecords<'a> {
    pub(crate) connection: &'a Connection,
    /// The number of the base's row in the register, which names its table and marks its rows.
    pub(crate) number: i64,
    pub(crate) table: String,
    /// The `.base` file's path, as failures name the base.
    pub(crate) base: String,
    pub(crate) columns: &'a RecordColumns,
}

impl<'a> BaseRecords<'a> {
    pub(crate) fn new(connection: &'a Connection, number: i64, base: &str, columns: &'a RecordColumns) -> Self {
        Self {
            connection,
            number,
            table: records_table(number),
            base: base.to_owned(),
            columns,
        }
    }

    /// Returns the record at `path`, matched without regard to case as paths are stored, so the caller compares the
    /// path returned where case matters.
    ///
    /// # Errors
    ///
    /// Returns [`RecordsError::NotFound`] when there is none.
    pub fn get(&self, path: &str) -> Result<StoredRecord, RecordsError> {
        self.reading(|folder| {
            let found = match folder.looked_up(path) {
                Some(stored) => self.stored(folder, "WHERE _path = ?", params![stored])?.pop(),
                None => None,
            };
            found.ok_or_else(|| self.not_found(path))
        })
    }

    /// Returns every record below the folder `folder`, with those of its subfolders when asked, in path order. All of
    /// them are read by one statement, so from one state of the database. Paths are compared exactly; the empty folder
    /// is the vault root.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn records_under(&self, folder: &str, includes_subfolders: bool) -> Result<Vec<StoredRecord>, RecordsError> {
        self.reading(|own| {
            let below = match own.reach(folder) {
                Reach::Within(below) => below,
                // Every record is deeper than a folder above the records folder.
                Reach::Above if includes_subfolders => "",
                Reach::Above | Reach::Apart => return Ok(Vec::new()),
            };
            // The empty folder starts every path, and nothing lies past them all, so it has no range.
            let (from, upto) = range_below(below);
            let range = "_path >= ?1 AND _path < ?2 AND substr(_path, 1, length(?1)) = ?1 COLLATE BINARY";
            let direct = "instr(substr(_path, length(?1) + 1), '/') = 0";
            let order = "ORDER BY _path COLLATE BINARY";
            // Only the parameters a clause mentions may be bound to it.
            match (below.is_empty(), includes_subfolders) {
                (true, true) => self.stored(own, order, params![]),
                (true, false) => self.stored(own, &format!("WHERE {direct} {order}"), params![from]),
                (false, true) => self.stored(own, &format!("WHERE {range} {order}"), params![from, upto]),
                (false, false) => self.stored(own, &format!("WHERE {range} AND {direct} {order}"), params![from, upto]),
            }
        })
    }

    /// Returns the paths of the records in the folders below `folder`, in path order, without reading anything else
    /// of them.
    pub(crate) fn paths_deeper(&self, folder: &str) -> Result<Vec<String>, RecordsError> {
        self.reading(|own| {
            let order = "ORDER BY _path COLLATE BINARY";
            let select = format!("SELECT _path COLLATE BINARY FROM {}", self.table);
            let below = match own.reach(folder) {
                Reach::Within(below) => below,
                Reach::Above => return self.paths(own, &format!("{select} {order}"), params![]),
                Reach::Apart => return Ok(Vec::new()),
            };
            let deeper = "instr(substr(_path, length(?1) + 1), '/') > 0";
            let (from, upto) = range_below(below);
            if below.is_empty() {
                return self.paths(own, &format!("{select} WHERE {deeper} {order}"), params![from]);
            }
            let within = format!("{} AND {deeper} {order}", below_folder(&self.table));
            self.paths(own, &within, params![from, upto])
        })
    }

    /// Returns every record's entry, in path order.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn entries(&self) -> Result<Vec<RecordEntry>, RecordsError> {
        self.reading(|folder| {
            let entries = self
                .connection
                .prepare_cached(&format!(
                    "SELECT {ENTRY} FROM {} ORDER BY _path COLLATE BINARY",
                    self.table
                ))?
                .query_map([], |row| read_entry(row, folder))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(entries)
        })
    }

    /// Returns the highest number any record of the base has ever been stored under as `<prefix>-<number>`, compared
    /// without regard to case, or 0. Storing raises it in the same transaction and nothing lowers it, so the key after
    /// it has never been used, and a refused record spends none.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn last_key(&self, prefix: &str) -> Result<u64, RecordsError> {
        let last: Option<i64> = self
            .connection
            .prepare_cached("SELECT last FROM counters WHERE base = ? AND prefix = ?")?
            .query_row(params![self.number, prefix], |row| row.get(0))
            .optional()?;
        Ok(last.and_then(|last| u64::try_from(last).ok()).unwrap_or_default())
    }

    /// Returns the paths of the records at `path`, below it, or at a folder it would lie in, without reading any
    /// other. Paths are compared exactly; the empty path is the vault root, which every record lies below.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn paths_around(&self, path: &str) -> Result<Vec<String>, RecordsError> {
        self.reading(|folder| {
            let every = format!("SELECT _path COLLATE BINARY FROM {}", self.table);
            let below = match folder.reach(path) {
                Reach::Within("") | Reach::Above => return self.paths(folder, &every, params![]),
                Reach::Within(below) => below,
                Reach::Apart => return Ok(Vec::new()),
            };
            let at = at_path(&self.table);
            let mut found = Vec::new();
            // The path itself and each folder above it, where a record would stand in the way.
            for (end, _) in below.match_indices('/').chain([(below.len(), "")]) {
                found.extend(self.paths(folder, &at, params![&below[..end]])?);
            }
            let (from, upto) = range_below(below);
            found.extend(self.paths(folder, &below_folder(&self.table), params![from, upto])?);
            Ok(found)
        })
    }

    /// Runs `read` with the base's records folder, as [`reading`] does.
    pub(crate) fn reading<T>(&self, read: impl FnOnce(&Folder) -> Result<T, RecordsError>) -> Result<T, RecordsError> {
        reading(self.connection, self.number, read)
    }

    /// The vault paths of the stored paths `sql` selects.
    pub(crate) fn paths(&self, folder: &Folder, sql: &str, values: impl Params) -> Result<Vec<String>, RecordsError> {
        let paths = self
            .connection
            .prepare_cached(sql)?
            .query_map(values, |row| row.get(0).map(|stored| folder.join(stored)))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(paths)
    }

    pub(crate) fn not_found(&self, path: &str) -> RecordsError {
        RecordsError::NotFound {
            base: self.base.clone(),
            path: path.to_owned(),
        }
    }

    /// The statement that reads whole records. Every column there is comes back, and each is found by name, since a
    /// declared one may not have been added yet. SQLite compiles the statement again by itself once one has been.
    pub(crate) fn selecting(&self, clause: &str) -> String {
        format!("SELECT {ENTRY}, * FROM {} {clause}", self.table)
    }

    fn stored(&self, folder: &Folder, clause: &str, values: impl Params) -> Result<Vec<StoredRecord>, RecordsError> {
        let mut statement = self.connection.prepare_cached(&self.selecting(clause))?;
        let mut rows = statement.query(values)?;
        let mut places = None;
        let mut records = Vec::new();
        while let Some(row) = rows.next()? {
            let places = match &places {
                Some(places) => places,
                // Looked up once a row has come, when the statement is sure to be compiled for the table as it is.
                None => places.insert(Places::try_from((row.as_ref(), self.columns))?),
            };
            records.push(places.read(row, folder)?);
        }
        Ok(records)
    }
}

/// Where in a row of [`BaseRecords::selecting`] the body and each field are.
struct Places<'a> {
    body: usize,
    fields: Vec<(&'a str, ColumnType, usize)>,
}

impl<'a> TryFrom<(&Statement<'_>, &'a RecordColumns)> for Places<'a> {
    type Error = rusqlite::Error;

    fn try_from((statement, columns): (&Statement<'_>, &'a RecordColumns)) -> Result<Self, Self::Error> {
        let found: BTreeMap<&str, usize> = statement
            .column_names()
            .enumerate()
            .map(|(index, name)| (name, index))
            .collect();
        Ok(Self {
            body: statement.column_index("_body")?,
            fields: columns
                .fields()
                .filter_map(|(name, column_type)| found.get(name).map(|index| (name, column_type, *index)))
                .collect(),
        })
    }
}

impl Places<'_> {
    fn read(&self, row: &Row<'_>, folder: &Folder) -> rusqlite::Result<StoredRecord> {
        let RecordEntry {
            path,
            content_hash,
            size,
            created,
            modified,
            revision,
        } = read_entry(row, folder)?;
        let mut frontmatter = Map::new();
        for (name, column_type, index) in &self.fields {
            if let Some(value) = json_value(row, *index, *column_type)? {
                frontmatter.insert((*name).to_owned(), value);
            }
        }
        Ok(StoredRecord {
            record: Record {
                path,
                frontmatter,
                body: row.get(self.body)?,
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

fn read_entry(row: &Row<'_>, folder: &Folder) -> rusqlite::Result<RecordEntry> {
    let hash: String = row.get(1)?;
    let time = |index: usize| -> rusqlite::Result<OffsetDateTime> {
        let text: String = row.get(index)?;
        OffsetDateTime::parse(&text, &Rfc3339).map_err(|error| unreadable(index, Box::new(error)))
    };
    Ok(RecordEntry {
        path: folder.join(row.get(0)?),
        content_hash: ContentHash::try_from(hash).map_err(|error| unreadable(1, Box::new(error)))?,
        size: u64::try_from(row.get::<_, i64>(2)?).unwrap_or_default(),
        created: time(3)?,
        modified: time(4)?,
        revision: row.get(5)?,
    })
}

/// A stored text that does not say what its column should.
pub(crate) fn unreadable(index: usize, error: Box<dyn std::error::Error + Send + Sync>) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(index, Type::Text, error)
}

/// The text every path below `folder` starts with, and the first text past all of them: `0` follows `/`.
pub(crate) fn range_below(folder: &str) -> (String, String) {
    if folder.is_empty() {
        (String::new(), String::new())
    } else {
        (format!("{folder}/"), format!("{folder}0"))
    }
}

/// The record at exactly one path. The first comparison is the one the index on `_path` answers.
pub(crate) fn at_path(table: &str) -> String {
    format!("SELECT _path COLLATE BINARY FROM {table} WHERE _path = ?1 AND _path = ?1 COLLATE BINARY")
}

/// The records from `?1`, a folder with its `/`, up to `?2`.
pub(crate) fn below_folder(table: &str) -> String {
    format!(
        "SELECT _path COLLATE BINARY FROM {table} WHERE _path >= ?1 AND _path < ?2 \
         AND substr(_path, 1, length(?1)) = ?1 COLLATE BINARY"
    )
}

/// Returns the declared columns the base's table has, refusing when the template no longer declares one of them as it
/// was: carrying on would hide or misread the values stored in it.
pub(crate) fn held_columns(
    connection: &Connection,
    number: i64,
    base: &str,
    columns: &RecordColumns,
) -> Result<BTreeSet<String>, RecordsError> {
    let held = connection
        .prepare_cached("SELECT name, type FROM columns WHERE base = ?")?
        .query_map(params![number], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<BTreeMap<String, String>>>()?;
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

#[cfg(test)]
#[path = "records_test.rs"]
mod tests;
