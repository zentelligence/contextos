//! The records several bases hold in the folders asked about, all read from one state of the database.

use rusqlite::{Transaction, TransactionBehavior};

use crate::records::held_columns;
use crate::{BaseId, BaseRecords, RecordColumns, RecordsError, StoredRecord, VaultDatabase};

/// The records wanted of one base.
#[derive(Clone, Copy, Debug)]
pub struct FolderRead<'a> {
    pub id: &'a BaseId,
    pub columns: &'a RecordColumns,
    /// The vault-relative folder, empty for the vault root.
    pub folder: &'a str,
    pub includes_subfolders: bool,
}

/// What one [`FolderRead`] found. A base that cannot be read fails alone.
pub type FolderFound = Result<Vec<StoredRecord>, RecordsError>;

impl VaultDatabase {
    /// Answers each read with one statement over that base's records, all within one transaction, so that no change
    /// made meanwhile is seen by one and not another. The answers are in the order asked for.
    ///
    /// # Errors
    ///
    /// Returns a storage failure that keeps the transaction from starting or ending. A failure of one base is its own
    /// answer.
    pub fn read_folders(&mut self, reads: &[FolderRead<'_>]) -> Result<Vec<FolderFound>, RecordsError> {
        let reading = Transaction::new_unchecked(&self.connection, TransactionBehavior::Deferred)?;
        let found = reads.iter().map(|read| self.read_folder(read)).collect();
        reading.commit()?;
        Ok(found)
    }

    fn read_folder(&self, read: &FolderRead<'_>) -> FolderFound {
        let row = self.required_row(read.id)?;
        let base = &row.base.location.path;
        held_columns(&self.connection, row.number, base, read.columns)?;
        BaseRecords::new(&self.connection, row.number, base, read.columns)
            .records_under(read.folder, read.includes_subfolders)
    }
}

#[cfg(test)]
#[path = "folders_test.rs"]
mod tests;
