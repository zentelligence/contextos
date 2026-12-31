use std::cell::RefCell;

use super::*;
use crate::test_support::{READINGS, Readings, T0, TestResult, code, open, reading};

#[test]
fn a_missing_database_is_reported_and_never_created_empty() -> TestResult {
    let state = tempfile::tempdir()?;
    for access in [Access::Change, Access::Look] {
        assert_eq!(
            code(VaultDatabase::open(state.path(), access)),
            Some("records/database-missing")
        );
    }
    assert_eq!(std::fs::read_dir(state.path())?.count(), 0);
    Ok(())
}

#[test]
fn creating_where_a_database_is_opens_it_and_keeps_its_records() -> TestResult {
    let mut readings = Readings::new()?;
    readings.records()?.insert(&reading("R-001", "next"), T0)?;

    let mut again = VaultDatabase::open_or_create(readings.directory.path())?;

    let records = again.records_of(&readings.id, &readings.columns)?;
    assert_eq!(records.entries()?.len(), 1);
    Ok(())
}

#[test]
fn a_vault_has_one_file_for_all_its_bases_and_nothing_beside_it_at_rest() -> TestResult {
    let mut readings = Readings::new()?;
    let declared = readings.columns.clone();
    crate::test_support::register(
        &mut readings.database,
        "books.base",
        &declared,
        crate::BaseRole::Primary,
    )?;
    readings.records()?.insert(&reading("R-001", "next"), T0)?;

    let names: Vec<_> = std::fs::read_dir(readings.directory.path())?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<_, _>>()?;

    assert_eq!(names, ["bases.sqlite"]);
    assert_eq!(
        database_file(readings.directory.path()),
        readings.directory.path().join("bases.sqlite")
    );
    assert!(readings.database.base_at(READINGS)?.is_some());
    Ok(())
}

#[test]
fn a_file_that_is_not_a_database_is_reported_and_left_as_it_is() -> TestResult {
    let state = tempfile::tempdir()?;
    let file = database_file(state.path());
    let garbage = "not a database ".repeat(400);
    std::fs::write(&file, &garbage)?;

    assert_eq!(code(open(state.path())), Some("records/database-damaged"));
    assert_eq!(
        code(VaultDatabase::open_or_create(state.path())),
        Some("records/database-damaged")
    );
    assert_eq!(std::fs::read_to_string(&file)?, garbage);
    Ok(())
}

#[test]
fn an_empty_file_or_another_layout_is_incompatible_and_left_as_it_is() -> TestResult {
    let state = tempfile::tempdir()?;
    let file = database_file(state.path());
    std::fs::write(&file, b"")?;
    assert_eq!(code(open(state.path())), Some("records/database-incompatible"));
    assert_eq!(std::fs::read(&file)?, b"");

    rusqlite::Connection::open(&file)?.execute_batch("CREATE TABLE owner (base); PRAGMA user_version = 2;")?;
    let before = std::fs::read(&file)?;

    assert_eq!(code(open(state.path())), Some("records/database-incompatible"));
    assert_eq!(std::fs::read(&file)?, before);
    Ok(())
}

#[test]
fn every_commit_is_flushed_through_to_the_drive() -> TestResult {
    let readings = Readings::new()?;
    let opened = readings.again()?;
    for database in [&readings.database, &opened] {
        let pragma = |name: &str| {
            database
                .connection
                .pragma_query_value(None, name, |row| row.get::<_, i64>(0))
        };
        assert_eq!(pragma("fullfsync")?, 1);
        assert_eq!(pragma("synchronous")?, 3);
    }
    Ok(())
}

#[test]
fn every_table_refuses_a_value_of_another_type() -> TestResult {
    let readings = Readings::new()?;

    let loose: Vec<String> = readings
        .database
        .connection
        .prepare("SELECT name FROM pragma_table_list WHERE schema = 'main' AND name NOT LIKE 'sqlite%' AND strict = 0")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;

    assert_eq!(loose, [] as [String; 0]);
    Ok(())
}

#[test]
fn a_journal_left_without_its_database_is_set_aside_rather_than_played_into_a_new_one() -> TestResult {
    let state = tempfile::tempdir()?;
    let journal = state.path().join("bases.sqlite-journal");
    std::fs::write(&journal, [7_u8; 600])?;

    VaultDatabase::open_or_create(state.path())?;

    assert!(!journal.exists());
    assert_eq!(
        std::fs::read(state.path().join("bases.sqlite.orphaned-journal"))?,
        [7_u8; 600]
    );
    Ok(())
}

/// Places files as the host does, noting each step, and fails at the folder `refuses` if it is asked to settle it.
#[derive(Default)]
struct Watched {
    steps: RefCell<Vec<(&'static str, PathBuf)>>,
    refuses: Option<PathBuf>,
}

impl PlacesFiles for Watched {
    fn keep(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        HostFiles.keep(from, to)
    }

    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        self.steps.borrow_mut().push(("rename", to.to_path_buf()));
        HostFiles.rename(from, to)
    }

    fn settle(&self, directory: &Path) -> std::io::Result<()> {
        self.steps.borrow_mut().push(("settle", directory.to_path_buf()));
        if self.refuses.as_deref() == Some(directory) {
            return Err(std::io::Error::other("refused"));
        }
        HostFiles.settle(directory)
    }
}

#[test]
fn a_new_database_is_on_the_disk_under_its_name_before_it_is_handed_over() -> TestResult {
    let root = tempfile::tempdir()?;
    let new = root.path().join("state");
    let old = tempfile::tempdir()?;
    let first = Watched::default();
    let second = Watched::default();

    VaultDatabase::open_or_create_with(&new, &first)?;
    VaultDatabase::open_or_create_with(old.path(), &second)?;

    // The folder was new the first time, so its own name had to reach the disk too.
    assert_eq!(
        first.steps.take(),
        [
            ("rename", database_file(&new)),
            ("settle", new.clone()),
            ("settle", root.path().to_path_buf())
        ]
    );
    assert_eq!(
        second.steps.take(),
        [
            ("rename", database_file(old.path())),
            ("settle", old.path().to_path_buf())
        ]
    );
    Ok(())
}

#[test]
fn a_new_database_whose_folder_cannot_be_flushed_is_not_reported_as_made() -> TestResult {
    let state = tempfile::tempdir()?;
    let files = Watched {
        refuses: Some(state.path().to_path_buf()),
        ..Watched::default()
    };

    for _ in 0..2 {
        let made = VaultDatabase::open_or_create_with(state.path(), &files);

        assert_eq!(code(made), Some("records/storage"));
    }
    Ok(())
}

#[test]
fn a_change_holds_the_write_lock_before_it_has_read_or_written_anything() -> TestResult {
    let readings = Readings::new()?;
    // A writer that does not go through the vault's write lock, and does not wait.
    let other = rusqlite::Connection::open(database_file(readings.directory.path()))?;
    other.busy_timeout(std::time::Duration::ZERO)?;

    let change = readings.database.writing()?;

    let taken = other.execute_batch("BEGIN IMMEDIATE");
    assert_eq!(
        taken.err().and_then(|error| error.sqlite_error_code()),
        Some(rusqlite::ErrorCode::DatabaseBusy)
    );
    drop(change);
    other.execute_batch("BEGIN IMMEDIATE; ROLLBACK")?;
    Ok(())
}
