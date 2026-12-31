//! Which database is read after the file has been changed under the one held open. Windows lets no file that is open be
//! replaced, and lists no open files as Linux does, so neither can be tried there.
#![cfg(unix)]

use contextos_records::{Access, VaultDatabase, database_file};

use super::Database;
use crate::record_store::error::RecordIssue;

type BoxError = Box<dyn std::error::Error>;

/// Which opening of the database answered.
fn opening(database: &Database) -> Result<Option<super::Seen>, RecordIssue> {
    database.with(Access::Change, |held| Ok(held.map(|(_, seen)| seen)))
}

/// The paths of the files this process has open.
#[cfg(target_os = "linux")]
fn open_files() -> Result<Vec<std::path::PathBuf>, BoxError> {
    Ok(std::fs::read_dir("/proc/self/fd")?
        .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
        .collect())
}

/// Windows replaces no file that is open, so a rebuild could not put a new database in the place of one held here.
#[cfg(target_os = "linux")]
#[test]
fn a_database_about_to_be_replaced_is_let_go_and_opened_again_afterwards() -> Result<(), BoxError> {
    let directory = tempfile::tempdir()?;
    drop(VaultDatabase::open_or_create(directory.path())?);
    let file = database_file(directory.path()).canonicalize()?;
    let database = Database::from(Some(directory.path().to_path_buf()));
    let first = opening(&database)?.ok_or("there is a database")?;
    assert!(open_files()?.contains(&file), "the database is not held open");

    let open = database.released(open_files)?;
    let next = opening(&database)?.ok_or("there is a database")?;

    assert!(!open.contains(&file), "the database is still open");
    assert_ne!(first.opened, next.opened);
    Ok(())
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
