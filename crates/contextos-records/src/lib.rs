//! Keeps the records of a vault's bases in SQLite: one database for the vault, holding a register of its bases, a
//! records table for each, and the columns, counters, and generated notes of them all.

mod base_id;
mod columns;
mod condition;
mod connection;
mod copy;
mod database;
mod error;
mod exports;
mod folders;
mod layout;
mod patience;
mod rebuild;
mod records;
mod register;
mod relative;
mod replace;
mod values;
mod writes;

#[cfg(test)]
mod test_support;

pub use base_id::{BaseId, InvalidBaseId, NewBaseId};
pub use columns::{ColumnType, RecordColumn, RecordColumns, RecordColumnsError};
pub use condition::{DatabaseCondition, inspect_database};
pub use copy::{CopyChanges, NoteCopy};
pub use database::{Access, DataVersion, VaultDatabase, database_file};
pub use error::RecordsError;
pub use exports::{Export, Exporting};
pub use folders::{FolderFound, FolderListed, FolderRead, Listed};
pub use rebuild::{Rebuild, Salvage, SalvagedBase, survey_damaged};
pub use records::{BaseRecords, Record, RecordEntry, StoredRecord};
pub use register::{BaseLocation, BaseRole, BaseSummary, Holdings, NewBase, RegisteredBase};
pub use replace::{HostFiles, PlacesFiles};
