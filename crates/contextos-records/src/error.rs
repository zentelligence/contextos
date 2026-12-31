use contextos_core::ContentHash;
use rusqlite::ErrorCode;
use thiserror::Error;

use crate::{BaseId, RecordColumnsError};

/// Typed failures of a vault's record database. A failure of the database itself affects every base it holds, so it
/// names none; one of a base's records names the base. No message carries a record's value.
#[derive(Debug, Error)]
pub enum RecordsError {
    /// The database is not where it should be. It is never created by opening it, which would present empty bases.
    #[error("the vault's record database is missing")]
    Missing,
    #[error("the vault's record database is not one this server can use")]
    Incompatible,
    #[error("the vault's record database is damaged")]
    Damaged,
    #[error("the vault's record database is in use by another process")]
    Busy,
    #[error("a change to the vault's record database was interrupted and is still to be finished")]
    Interrupted,
    /// Asked to replace a database that can still be used.
    #[error("the vault's record database is not missing or damaged, so it is not replaced")]
    NotLost,
    #[error("the vault's record database has no base with the id {}", .base_id.as_ref())]
    BaseMissing { base_id: BaseId },
    #[error("the vault's record database already has a base with the id or the path of {base}")]
    Registered { base: String },
    /// Asked to overwrite from notes a base whose records the database alone holds.
    #[error("the records of {base} are kept primarily in the database and are never replaced from its notes")]
    Primary { base: String },
    #[error("column {name:?} was removed from the template or given another type, but the database of {base} holds it")]
    ColumnChanged { base: String, name: String },
    #[error("{base} has no record at {path}")]
    NotFound { base: String, path: String },
    #[error("{base} already has a record with the id of {path}")]
    DuplicateId { base: String, path: String },
    /// A path that cannot be stored, since only the part below the registered folder is.
    #[error("{path} is not in the folder {base} is registered to keep its records in")]
    OutsideFolder { base: String, path: String },
    #[error("{base} already has a record at {path}")]
    DuplicatePath { base: String, path: String },
    #[error("the record at {path} changed since it was read")]
    Conflict {
        base: String,
        path: String,
        current: ContentHash,
    },
    #[error(transparent)]
    Columns(#[from] RecordColumnsError),
    #[error("the vault's record database could not be read or written")]
    Storage {
        #[source]
        source: rusqlite::Error,
    },
    /// A step of putting a database in place failed. What was there is still there or set aside.
    #[error("the vault's record database could not be put in place")]
    Place {
        #[source]
        source: std::io::Error,
    },
    #[error("the folder of the vault's record database could not be read or written")]
    Folder {
        #[source]
        source: std::io::Error,
    },
}

/// A failure of SQLite's that says nothing about a particular record.
impl From<rusqlite::Error> for RecordsError {
    fn from(source: rusqlite::Error) -> Self {
        match source.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => Self::Busy,
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => Self::Damaged,
            _ => Self::Storage { source },
        }
    }
}

impl RecordsError {
    /// Returns the stable machine-readable error code.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Missing => "records/database-missing",
            Self::Incompatible => "records/database-incompatible",
            Self::Damaged => "records/database-damaged",
            Self::Busy => "records/database-busy",
            Self::Interrupted => "records/database-interrupted",
            Self::NotLost => "records/database-not-lost",
            Self::BaseMissing { .. } => "records/base-missing",
            Self::Registered { .. } => "records/base-registered",
            Self::Primary { .. } => "records/primary-changed",
            Self::ColumnChanged { .. } => "records/column-changed",
            Self::NotFound { .. } => "records/not-found",
            Self::DuplicateId { .. } => "records/duplicate-id",
            Self::DuplicatePath { .. } => "records/duplicate-path",
            Self::OutsideFolder { .. } => "records/outside-folder",
            Self::Conflict { .. } => "io/conflict",
            Self::Columns(error) => error.code(),
            Self::Storage { .. } | Self::Folder { .. } | Self::Place { .. } => "records/storage",
        }
    }

    /// Returns an actionable correction for this failure.
    #[must_use]
    pub const fn remediation(&self) -> &'static str {
        match self {
            Self::Missing => {
                "Restore bases.sqlite from a backup of the vault's sqlite directory. A vault folder that was moved or renamed has a different default directory: move the old one there, or set sqlite_directory to it."
            }
            Self::Incompatible => "Update every contextos on this host to the same version, and retry.",
            Self::Damaged => "Restore bases.sqlite from a backup, and retry.",
            Self::Busy => "Retry once the other process has finished.",
            Self::Interrupted => "Read or change one of the base's records, which finishes the change.",
            Self::NotLost => "Use the database as it is.",
            Self::BaseMissing { .. } => {
                "Restore a bases.sqlite that holds the base, or rebuild the base from its notes."
            }
            Self::Registered { .. } => "Use the base already registered, or give this one another path and id.",
            Self::Primary { .. } => "Declare primary: sqlite again in the base's sidecar, and retry.",
            Self::ColumnChanged { .. } => "Put the column back in the template as it was, and retry.",
            Self::NotFound { .. } => "Check the path, and retry.",
            Self::DuplicateId { .. } => "Use another id, or update the existing record.",
            Self::DuplicatePath { .. } => "Use another path, or update the existing record.",
            Self::OutsideFolder { .. } => "Use a path in the folder the base's filters name, and retry.",
            Self::Conflict { .. } => "Read the record again, reapply the change, and retry with its new content_hash.",
            Self::Columns(error) => error.remediation(),
            Self::Place { .. } => {
                "Check that the vault's sqlite directory is writable and has free space, stop any other program that has \
                 bases.sqlite open, such as another contextos server, and retry."
            }
            Self::Storage { .. } | Self::Folder { .. } => {
                "Check that the vault's sqlite directory is writable and has free space, and retry."
            }
        }
    }
}
