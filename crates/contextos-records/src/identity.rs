//! Which database is whose. A database has a permanent id, which its base's sidecar holds and its file is named by, so
//! that it stays the base's own however the `.base` file is renamed. The database records the base that last wrote to
//! it, and the folder that base's filters named then.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use crate::marker::EXTENSION as MARKER_EXTENSION;
use crate::store::{connect_as, connect_existing, storage_error, time_text};
use crate::{Access, RecordsError, SqliteRecords};

/// The folder under the state directory that holds every record database.
pub(crate) const FOLDER: &str = "records";
/// How many hexadecimal digits an id has.
const ID_DIGITS: usize = 32;

/// A record database's permanent id: 32 lower-case hexadecimal digits.
///
/// An id is read from a sidecar, which anyone may have written, and becomes a file name. Nothing else is one, so no
/// id can name a path, and no two differ only by case.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct DatabaseId(String);

/// The text given is not a database id.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("a database id is 32 lower-case hexadecimal digits")]
pub struct InvalidDatabaseId;

impl TryFrom<&str> for DatabaseId {
    type Error = InvalidDatabaseId;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        let plain = value.len() == ID_DIGITS && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        plain.then(|| Self(value.to_owned())).ok_or(InvalidDatabaseId)
    }
}

impl AsRef<str> for DatabaseId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// What a new database's id is derived from: the base it is made for, and when.
#[derive(Clone, Copy, Debug)]
pub struct NewDatabase<'a> {
    /// The `.base` file's vault-relative path, with `/` separators.
    pub base: &'a str,
    pub at: OffsetDateTime,
}

impl From<NewDatabase<'_>> for DatabaseId {
    fn from(value: NewDatabase<'_>) -> Self {
        let mut digest = Sha256::new();
        digest.update(value.base.as_bytes());
        // No path holds a NUL, so the two parts cannot run into each other.
        digest.update([0]);
        digest.update(time_text(value.at).as_bytes());
        let mut id = String::with_capacity(ID_DIGITS);
        for byte in digest.finalize().iter().take(ID_DIGITS / 2) {
            let _ = write!(id, "{byte:02x}");
        }
        Self(id)
    }
}

/// The base a database belongs to, as it stood at the last write.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Owner {
    /// The `.base` file's vault-relative path, with `/` separators.
    pub base: String,
    /// The vault-relative folder the base's filters confined its records to.
    pub folder: String,
    pub includes_subfolders: bool,
}

/// What a database is to its base.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DatabaseRole {
    /// The only full copy of the base's records.
    Primary,
    /// A copy of the base's notes, which hold the records.
    Secondary,
}

/// The name each role is stored under.
const ROLES: [(DatabaseRole, &str); 2] = [
    (DatabaseRole::Primary, "primary"),
    (DatabaseRole::Secondary, "secondary"),
];

impl ToSql for DatabaseRole {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        let name = if *self == Self::Primary { ROLES[0].1 } else { ROLES[1].1 };
        Ok(ToSqlOutput::from(name))
    }
}

impl FromSql for DatabaseRole {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let stored = value.as_str()?;
        ROLES
            .iter()
            .find(|(_, name)| *name == stored)
            .map(|(role, _)| *role)
            .ok_or(FromSqlError::InvalidType)
    }
}

/// What can be told of a database without opening it for its records.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DatabaseSummary {
    pub owner: Owner,
    pub holds_records: bool,
    /// Whether any key number has been counted, so that numbers would be assigned again were the database lost.
    pub counted_keys: bool,
    pub role: DatabaseRole,
}

/// Returns where the database with `id` is kept under `state_directory`, whether or not it exists.
#[must_use]
pub fn database_file(state_directory: &Path, id: &DatabaseId) -> PathBuf {
    state_directory.join(FOLDER).join(format!("{}.sqlite", id.as_ref()))
}

/// What the folder of record databases held when it was listed.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RecordsFolderListing {
    pub databases: BTreeSet<DatabaseId>,
    /// The file of every marker, in order. A marker is only ever replaced whole, so one whose file has not changed
    /// says what it said.
    pub markers: Vec<PathBuf>,
}

/// Lists the databases and markers of the state directory in one reading of their folder, none when it has never held
/// one.
///
/// # Errors
///
/// Returns the failure to read that folder.
pub fn list_records_folder(state_directory: &Path) -> std::io::Result<RecordsFolderListing> {
    let entries = match std::fs::read_dir(state_directory.join(FOLDER)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(RecordsFolderListing::default()),
        Err(error) => return Err(error),
    };
    let mut listing = RecordsFolderListing::default();
    for entry in entries {
        let path = entry?.path();
        let Some(extension) = path.extension() else {
            continue;
        };
        if extension == MARKER_EXTENSION {
            listing.markers.push(path);
        } else if extension == "sqlite"
            // A journal beside a database comes and goes with each write to it.
            && let Some(Ok(id)) = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(DatabaseId::try_from)
        {
            listing.databases.insert(id);
        }
    }
    listing.markers.sort();
    Ok(listing)
}

/// The id of every record database in the state directory, none when it has never held one. Another process may have
/// created some of them.
///
/// # Errors
///
/// Returns the failure to read the folder that holds them.
pub fn database_ids(state_directory: &Path) -> std::io::Result<BTreeSet<DatabaseId>> {
    Ok(list_records_folder(state_directory)?.databases)
}

/// Returns the owner of the database with `id` and whether it holds any record, or `None` when there is no such
/// database. Nothing is written.
///
/// # Errors
///
/// Returns why the file cannot be read as a record database.
pub fn database_summary(state_directory: &Path, id: &DatabaseId) -> Result<Option<DatabaseSummary>, RecordsError> {
    database_summary_as(Access::Change, state_directory, id)
}

/// As [`database_summary`], on a connection that can write only when `access` asks for one.
///
/// # Errors
///
/// Returns why the file cannot be read as a record database.
pub fn database_summary_as(
    access: Access,
    state_directory: &Path,
    id: &DatabaseId,
) -> Result<Option<DatabaseSummary>, RecordsError> {
    let file = database_file(state_directory, id);
    let name = || id.as_ref().to_owned();
    match file.try_exists() {
        Ok(true) => {}
        Ok(false) => return Ok(None),
        Err(source) => return Err(RecordsError::Folder { base: name(), source }),
    }
    let failed = |source| storage_error(&name(), source);
    let connection = connect_as(access, &file, &name())?;
    read_summary(&connection)
        .map_err(failed)?
        .map(Some)
        .ok_or_else(|| RecordsError::Incompatible { base: name() })
}

/// Returns the path of every record in the database with `id`, none when there is no such database. Nothing is written.
///
/// # Errors
///
/// Returns why the file cannot be read as a record database.
pub fn record_paths(state_directory: &Path, id: &DatabaseId) -> Result<Vec<String>, RecordsError> {
    record_paths_as(Access::Change, state_directory, id)
}

/// As [`record_paths`], on a connection that can write only when `access` asks for one.
///
/// # Errors
///
/// Returns why the file cannot be read as a record database.
pub fn record_paths_as(access: Access, state_directory: &Path, id: &DatabaseId) -> Result<Vec<String>, RecordsError> {
    if database_summary_as(access, state_directory, id)?.is_none() {
        return Ok(Vec::new());
    }
    let connection = connect_as(access, &database_file(state_directory, id), id.as_ref())?;
    let read = || {
        connection
            .prepare("SELECT _path FROM records")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()
    };
    read().map_err(|source| storage_error(id.as_ref(), source))
}

/// What an open database says of itself, or `None` when it names no owner.
pub(crate) fn read_summary(connection: &Connection) -> rusqlite::Result<Option<DatabaseSummary>> {
    let Some(owner) = read_owner(connection)? else {
        return Ok(None);
    };
    let holds_records = connection.query_row("SELECT EXISTS (SELECT 1 FROM records)", [], |row| row.get(0))?;
    let counted_keys = connection.query_row("SELECT EXISTS (SELECT 1 FROM counters WHERE last > 0)", [], |row| {
        row.get(0)
    })?;
    let role = connection.query_row("SELECT role FROM owner", [], |row| row.get(0))?;
    Ok(Some(DatabaseSummary {
        owner,
        holds_records,
        counted_keys,
        role,
    }))
}

fn read_owner(connection: &Connection) -> rusqlite::Result<Option<Owner>> {
    connection
        .query_row("SELECT base, folder, subfolders FROM owner", [], |row| {
            Ok(Owner {
                base: row.get(0)?,
                folder: row.get(1)?,
                includes_subfolders: row.get(2)?,
            })
        })
        .optional()
}

/// Records `owner` as the base that owns the database `id`, writing nothing when it already does.
///
/// # Errors
///
/// Returns [`RecordsError::Missing`] when there is no such database, and otherwise why it cannot be used.
pub fn claim_database(state_directory: &Path, id: &DatabaseId, owner: &Owner) -> Result<(), RecordsError> {
    let Some(summary) = database_summary(state_directory, id)? else {
        return Err(RecordsError::Missing {
            base: owner.base.clone(),
        });
    };
    if summary.owner == *owner {
        return Ok(());
    }
    let file = database_file(state_directory, id);
    update_owner(&connect_existing(&file, &owner.base)?, owner).map_err(|source| storage_error(&owner.base, source))
}

impl SqliteRecords {
    /// Records `owner` as the base this database belongs to, writing nothing when it already is.
    ///
    /// # Errors
    ///
    /// Returns a storage failure.
    pub fn claim(&mut self, owner: &Owner) -> Result<(), RecordsError> {
        update_owner(&self.connection, owner).map_err(|source| storage_error(&self.base, source))
    }
}

fn update_owner(connection: &Connection, owner: &Owner) -> rusqlite::Result<()> {
    connection
        .execute(
            "UPDATE owner SET base = ?1, folder = ?2, subfolders = ?3 \
             WHERE base IS NOT ?1 OR folder IS NOT ?2 OR subfolders IS NOT ?3",
            params![owner.base, owner.folder, owner.includes_subfolders],
        )
        .map(|_| ())
}

#[cfg(test)]
#[path = "identity_test.rs"]
mod tests;
