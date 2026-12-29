use contextos_core::ContentHash;
use thiserror::Error;

use crate::RecordColumnsError;

/// Typed failures of a base's record database. No message carries a record's value.
#[derive(Debug, Error)]
pub enum RecordsError {
    /// The database is not where it should be. It is never created in its place, which would present an empty base.
    #[error("the record database of {base} is missing")]
    Missing { base: String },
    #[error("the record database of {base} already exists")]
    Exists { base: String },
    /// The file belongs to another base or was written by an incompatible server.
    #[error("the record database found for {base} is not one this server can use for it")]
    Incompatible { base: String },
    /// Asked to replace a database that holds the only full copy of its records.
    #[error("the record database of {base} is its primary store and is never replaced")]
    Primary { base: String },
    #[error("the record database of {base} is damaged")]
    Damaged { base: String },
    #[error("the record database of {base} is in use by another process")]
    Busy { base: String },
    #[error("a change to the record database of {base} was interrupted and is still to be finished")]
    Interrupted { base: String },
    #[error("column {name:?} was removed from the template or given another type, but the database of {base} holds it")]
    ColumnChanged { base: String, name: String },
    #[error("{base} has no record at {path}")]
    NotFound { base: String, path: String },
    #[error("{base} already has a record with the id of {path}")]
    DuplicateId { base: String, path: String },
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
    #[error("the record database of {base} could not be read or written")]
    Storage {
        base: String,
        #[source]
        source: rusqlite::Error,
    },
    /// A step of putting a rebuilt database in place failed. What was there is still there or set aside.
    #[error("the record database of {base} could not be put in place")]
    Place {
        base: String,
        #[source]
        source: std::io::Error,
    },
    /// A marker saying which base owns a database does not say so.
    #[error("the record marker {marker:?} does not name a database and its base")]
    InvalidMarker { marker: String },
    #[error("the record marker {marker:?} could not be read or written")]
    Marker {
        marker: String,
        #[source]
        source: std::io::Error,
    },
    #[error("the folder for the record database of {base} could not be created")]
    Folder {
        base: String,
        #[source]
        source: std::io::Error,
    },
}

impl RecordsError {
    /// Returns the stable machine-readable error code.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Missing { .. } => "records/database-missing",
            Self::Exists { .. } => "records/database-exists",
            Self::Incompatible { .. } => "records/database-incompatible",
            Self::Primary { .. } => "records/database-primary",
            Self::Damaged { .. } => "records/database-damaged",
            Self::Busy { .. } => "records/database-busy",
            Self::Interrupted { .. } => "records/database-interrupted",
            Self::ColumnChanged { .. } => "records/column-changed",
            Self::NotFound { .. } => "records/not-found",
            Self::DuplicateId { .. } => "records/duplicate-id",
            Self::DuplicatePath { .. } => "records/duplicate-path",
            Self::Conflict { .. } => "io/conflict",
            Self::Columns(error) => error.code(),
            Self::InvalidMarker { .. } => "records/invalid-marker",
            Self::Storage { .. } | Self::Folder { .. } | Self::Place { .. } | Self::Marker { .. } => "records/storage",
        }
    }

    /// Returns an actionable correction for this failure.
    #[must_use]
    pub const fn remediation(&self) -> &'static str {
        match self {
            Self::Missing { .. } => {
                "Restore the database from a backup. A vault folder that was moved or renamed looks for its databases under a new state directory: move the old one's records folder there, or set state_directory."
            }
            Self::Exists { .. } => "Open the existing database, or move it away first if its records are not wanted.",
            Self::Incompatible { .. } => "Update every contextos on this host to the same version, and retry.",
            Self::Primary { .. } => "Declare primary: sqlite again in the base's sidecar, and retry.",
            Self::Damaged { .. } => "Restore the database from a backup, and retry.",
            Self::Busy { .. } => "Retry once the other process has finished.",
            Self::Interrupted { .. } => "Read or change one of the base's records, which finishes the change.",
            Self::ColumnChanged { .. } => "Put the column back in the template as it was, and retry.",
            Self::NotFound { .. } => "Check the path, and retry.",
            Self::DuplicateId { .. } => "Use another id, or update the existing record.",
            Self::DuplicatePath { .. } => "Use another path, or update the existing record.",
            Self::Conflict { .. } => "Read the record again, reapply the change, and retry with its new content_hash.",
            Self::Columns(error) => error.remediation(),
            Self::InvalidMarker { .. } => {
                "Make the marker in the state directory's records folder hold its three lines (base:, folder:, and subfolders:), or delete it if the database is not wanted."
            }
            Self::Storage { .. } | Self::Folder { .. } | Self::Place { .. } | Self::Marker { .. } => {
                "Check that the vault's state directory is writable and has free space, and retry."
            }
        }
    }
}
