//! Keeps a base's records in SQLite: the columns its template declares, and the database that holds them.

mod columns;
mod error;
mod store;

pub use columns::{ColumnType, RecordColumn, RecordColumns, RecordColumnsError};
pub use error::RecordsError;
pub use store::{Record, RecordDatabase, RecordEntry, SqliteRecords, StoredRecord, database_file, database_files};
