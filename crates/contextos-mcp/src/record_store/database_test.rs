//! Which database is read after the file has been changed under the one held open.

use contextos_records::{Access, VaultDatabase, database_file};

use super::Database;
use crate::record_store::error::RecordIssue;

type BoxError = Box<dyn std::error::Error>;

/// Which opening of the database answered.
fn opening(database: &Database) -> Result<Option<super::Seen>, RecordIssue> {
    database.with(Access::Change, |held| Ok(held.map(|(_, seen)| seen)))
}

/// A restore can put another file in place while an operation is under way on the one that was there.
#[test]
fn a_database_replaced_during_an_operation_is_opened_again_for_the_next() -> Result<(), BoxError> {
    let directory = tempfile::tempdir()?;
    let restored = tempfile::tempdir()?;
    drop(VaultDatabase::open_or_create(directory.path())?);
    drop(VaultDatabase::open_or_create(restored.path())?);
    let database = Database::from(Some(directory.path().to_path_buf()));
    let first = opening(&database)?.ok_or("there is a database")?;

    database.with(Access::Change, |_| {
        std::fs::rename(database_file(restored.path()), database_file(directory.path()))
            .map_err(|source| contextos_records::RecordsError::Folder { source })?;
        Ok(())
    })?;
    let next = opening(&database)?.ok_or("there is a database")?;

    assert_ne!(first.opened, next.opened);
    Ok(())
}
