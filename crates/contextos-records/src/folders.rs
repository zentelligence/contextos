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

/// The records of one base that a listing of a folder shows.
#[derive(Debug, Default)]
pub struct Listed {
    /// Those directly in the folder.
    pub records: Vec<StoredRecord>,
    /// The paths of those in the folders below it.
    pub deeper: Vec<String>,
}

/// What a listing found of one base. A base that cannot be read fails alone.
pub type FolderListed = Result<Listed, RecordsError>;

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

    /// What a listing of each read's folder shows of a base: the records directly in it, whole, and the path of each
    /// record deeper in it, which names a folder of the listing and is otherwise not read. `includes_subfolders` says
    /// whether there are deeper ones to name. All within one transaction, as [`VaultDatabase::read_folders`].
    ///
    /// # Errors
    ///
    /// As [`VaultDatabase::read_folders`].
    pub fn list_folders(&mut self, reads: &[FolderRead<'_>]) -> Result<Vec<FolderListed>, RecordsError> {
        let reading = Transaction::new_unchecked(&self.connection, TransactionBehavior::Deferred)?;
        let listed = reads.iter().map(|read| self.list_folder(read)).collect();
        reading.commit()?;
        Ok(listed)
    }

    fn list_folder(&self, read: &FolderRead<'_>) -> FolderListed {
        let records = self.read_folder(&FolderRead {
            includes_subfolders: false,
            ..*read
        })?;
        let deeper = if read.includes_subfolders {
            let row = self.required_row(read.id)?;
            let base = &row.base.location.path;
            BaseRecords::new(&self.connection, row.number, base, read.columns).paths_deeper(read.folder)?
        } else {
            Vec::new()
        };
        Ok(Listed { records, deeper })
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
