//! Keeps a base's records in SQLite: the columns its template declares, and the database that holds them.

mod columns;
mod condition;
mod copy;
mod error;
mod exports;
mod identity;
mod replace;
mod store;

pub use columns::{ColumnType, RecordColumn, RecordColumns, RecordColumnsError};
pub use condition::{DatabaseCondition, inspect_database};
pub use copy::NoteCopy;
pub use error::RecordsError;
pub use exports::{Export, Exporting};
pub use identity::{
    DatabaseId, DatabaseRole, DatabaseSummary, InvalidDatabaseId, NewDatabase, Owner, database_file, database_ids,
    database_summary, record_paths,
};
pub use replace::{HostFiles, PlacesFiles, Replacement};
pub use store::{Record, RecordDatabase, RecordEntry, SqliteRecords, StoredRecord};
