use std::path::{Path, PathBuf};

use super::*;
use crate::identity::database_file;

const ID: &str = "0123456789abcdef0123456789abcdef";

fn id() -> DatabaseId {
    DatabaseId::try_from(ID).unwrap_or_else(|_| unreachable!())
}

fn file(state: &Path) -> Result<PathBuf, std::io::Error> {
    let file = database_file(state, &id());
    std::fs::create_dir_all(state.join("records"))?;
    Ok(file)
}

fn sqlite(state: &Path, sql: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let file = file(state)?;
    rusqlite::Connection::open(&file)?.execute_batch(sql)?;
    Ok(file)
}

#[test]
fn what_is_not_a_readable_database_is_told_apart() -> Result<(), Box<dyn std::error::Error>> {
    let state = tempfile::tempdir()?;
    assert!(matches!(
        inspect_database(state.path(), &id()),
        DatabaseCondition::Missing
    ));

    let file = file(state.path())?;
    std::fs::write(
        &file,
        b"not a database, however long this line of text is made to be so",
    )?;
    assert!(matches!(
        inspect_database(state.path(), &id()),
        DatabaseCondition::Damaged
    ));

    std::fs::write(&file, b"")?;
    assert!(matches!(
        inspect_database(state.path(), &id()),
        DatabaseCondition::Empty
    ));

    std::fs::remove_file(&file)?;
    std::fs::create_dir(&file)?;
    assert!(matches!(
        inspect_database(state.path(), &id()),
        DatabaseCondition::Unreadable
    ));
    Ok(())
}

#[test]
fn another_layout_and_a_lock_are_not_damage() -> Result<(), Box<dyn std::error::Error>> {
    let state = tempfile::tempdir()?;
    let file = sqlite(state.path(), "CREATE TABLE other (value); PRAGMA user_version = 99;")?;
    assert!(matches!(
        inspect_database(state.path(), &id()),
        DatabaseCondition::Incompatible
    ));

    let holder = rusqlite::Connection::open(&file)?;
    holder.execute_batch("BEGIN EXCLUSIVE")?;
    assert!(matches!(inspect_database(state.path(), &id()), DatabaseCondition::Busy));
    Ok(())
}

#[test]
fn a_journal_still_to_be_played_back_is_neither_played_nor_taken_for_damage() -> Result<(), Box<dyn std::error::Error>>
{
    let state = tempfile::tempdir()?;
    let file = sqlite(state.path(), "CREATE TABLE other (value);")?;
    let journal = PathBuf::from(format!("{}-journal", file.display()));
    std::fs::write(&journal, [1_u8; 64])?;
    let before = (std::fs::read(&file)?, std::fs::read(&journal)?);

    assert!(matches!(
        inspect_database(state.path(), &id()),
        DatabaseCondition::Interrupted
    ));
    assert_eq!((std::fs::read(&file)?, std::fs::read(&journal)?), before);
    Ok(())
}
