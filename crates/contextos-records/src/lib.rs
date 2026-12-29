//! Keeps a base's records in SQLite: the columns its template declares, and the database that holds them.

mod columns;
mod condition;
mod copy;
mod error;
mod exports;
mod identity;
mod marker;
mod patience;
mod replace;
mod store;

pub use columns::{ColumnType, RecordColumn, RecordColumns, RecordColumnsError};
pub use condition::{DatabaseCondition, inspect_database};
pub use copy::{CopyChanges, NoteCopy};
pub use error::RecordsError;
pub use exports::{Export, Exporting};
pub use identity::{
    DatabaseId, DatabaseRole, DatabaseSummary, InvalidDatabaseId, NewDatabase, Owner, RecordsFolderListing,
    claim_database, database_file, database_ids, database_summary, database_summary_as, list_records_folder,
    record_paths, record_paths_as,
};
pub use marker::{PrimaryMarker, mark_primary, marker_files, primaries, unmark};
pub use replace::{HostFiles, PlacesFiles, Replacement};
pub use store::{Access, Record, RecordDatabase, RecordEntry, SqliteRecords, StoredRecord};
