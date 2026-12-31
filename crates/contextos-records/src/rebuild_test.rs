use std::collections::BTreeMap;
use std::ffi::OsString;

use serde_json::json;

use super::*;
use crate::test_support::{
    READINGS, Readings, T0, T1, TestResult, bases, code, columns, damage, hash_of, path_of, reading, reading_at,
    register,
};
use crate::{BaseRole, CopyChanges, Export, StoredRecord};

const BOOKS: &str = "memory/books.base";

/// The base of readings, a copy base of books, and their records, keys, and a generated note.
fn vault() -> Result<(Readings, BaseId, RecordColumns), Box<dyn std::error::Error>> {
    let mut readings = Readings::new()?;
    let declared = columns(&json!({"state": {"type": "text"}, "shelf": {"type": "number"}}))?;
    let books = register(&mut readings.database, BOOKS, &declared, BaseRole::Copy)?;
    let first = reading("R-007", "next");
    let mut records = readings.records()?;
    records.insert(&first, T0)?;
    records.insert(&reading("R-002", "next"), T1)?;
    records.record_export(
        &first.path,
        &Export {
            revision: 1,
            hash: hash_of("note"),
            exported: T1,
        },
    )?;
    let mut shelved = reading_at("memory/books/one.md", "B-030");
    shelved.frontmatter.insert("shelf".to_owned(), json!(2.0));
    readings.database.records_of(&books, &declared)?.insert(&shelved, T0)?;
    Ok((readings, books, declared))
}

/// Everything a base holds, as its own handle tells it.
type Held = (Vec<StoredRecord>, u64, u64, Option<Export>);

fn held(database: &mut VaultDatabase, id: &BaseId, columns: &RecordColumns) -> Result<Held, RecordsError> {
    let records = database.records_of(id, columns)?;
    Ok((
        records.records_under("", true)?,
        records.last_key("R")?,
        records.last_key("B")?,
        records.export(&path_of("R-007"))?,
    ))
}

fn files(folder: &Path) -> Result<BTreeMap<OsString, Vec<u8>>, std::io::Error> {
    std::fs::read_dir(folder)?
        .map(|entry| {
            let entry = entry?;
            Ok((entry.file_name(), std::fs::read(entry.path())?))
        })
        .collect()
}

/// Takes the last entry off the single page each of `btrees` starts on, so that the page still reads and simply holds
/// one entry fewer. Only SQLite's own check can tell.
fn lose_last_entries(database: &VaultDatabase, directory: &Path, btrees: &[&str]) -> TestResult {
    let size: i64 = database
        .connection
        .pragma_query_value(None, "page_size", |row| row.get(0))?;
    let file = database_file(directory);
    let mut bytes = std::fs::read(&file)?;
    for btree in btrees {
        let root: i64 =
            database
                .connection
                .query_row("SELECT rootpage FROM sqlite_schema WHERE name = ?", [btree], |row| {
                    row.get(0)
                })?;
        let page = usize::try_from((root - 1) * size)?;
        // A leaf of a table or of an index, whose count of entries follows its kind and its first free block.
        assert!(matches!(bytes[page], 0x0D | 0x0A), "{btree} is not held in one page");
        let entries = u16::from_be_bytes([bytes[page + 3], bytes[page + 4]]);
        bytes[page + 3..page + 5].copy_from_slice(&(entries - 1).to_be_bytes());
    }
    std::fs::write(&file, bytes)?;
    Ok(())
}

/// How many rows a statement on a connection of its own still returns, without an error.
fn seen(directory: &Path, rows: &str) -> rusqlite::Result<i64> {
    rusqlite::Connection::open(database_file(directory))?.query_row(
        &format!("SELECT count(*) FROM ({rows})"),
        [],
        |row| row.get(0),
    )
}

fn carried(salvage: &Salvage) -> Vec<(&str, bool)> {
    match salvage {
        Salvage::RegisterUnreadable => Vec::new(),
        Salvage::Bases(bases) => bases
            .iter()
            .map(|salvaged| (salvaged.base.location.path.as_str(), salvaged.carried))
            .collect(),
    }
}

#[test]
fn a_base_that_can_be_read_is_carried_as_it_was_and_one_that_cannot_is_named() -> TestResult {
    let (mut readings, books, declared) = vault()?;
    let readable = held(&mut readings.database, &readings.id, &readings.columns)?;
    let summary = readings.database.base_with_id(&readings.id)?;
    damage(&readings.database, readings.directory.path(), "records_2")?;
    let readings = readings.closed()?;
    assert_eq!(inspect_database(readings.directory.path()), DatabaseCondition::Damaged);
    let before = files(readings.directory.path())?;

    let surveyed = survey_damaged(readings.directory.path(), |_| true)?;

    assert_eq!(carried(&surveyed), [(BOOKS, false), (READINGS, true)]);
    assert_eq!(files(readings.directory.path())?, before, "a survey wrote something");

    let mut rebuild = Rebuild::begin(readings.directory.path())?;
    let salvage = rebuild.carry(|_| true)?;
    assert_eq!(salvage, surveyed);
    assert_eq!(rebuild.database().base_with_id(&readings.id)?, summary);
    assert_eq!(rebuild.database().base_with_id(&books)?, None);
    let across = held(rebuild.database(), &readings.id, &readings.columns)?;
    assert_eq!(across, readable);
    let added = register(rebuild.database(), BOOKS, &declared, BaseRole::Primary)?;
    rebuild.install(&HostFiles, &added, T1)?;

    let mut live = readings.again()?;
    assert_eq!(held(&mut live, &readings.id, &readings.columns)?, readable);
    Ok(())
}

#[test]
fn a_copy_is_carried_with_its_role_columns_values_and_revision() -> TestResult {
    let (mut readings, books, declared) = vault()?;
    let copy = held(&mut readings.database, &books, &declared)?;
    let summary = readings.database.base_with_id(&books)?;
    damage(&readings.database, readings.directory.path(), "records_1")?;

    let mut rebuild = Rebuild::begin(readings.directory.path())?;
    let salvage = rebuild.carry(|_| true)?;

    assert_eq!(carried(&salvage), [(BOOKS, true), (READINGS, false)]);
    assert_eq!(rebuild.database().base_with_id(&books)?, summary);
    assert_eq!(held(rebuild.database(), &books, &declared)?, copy);
    // The columns came across as they were declared, so another declaration is still refused.
    let retyped = columns(&json!({"state": {"type": "text"}, "shelf": {"type": "text"}}))?;
    assert_eq!(
        code(rebuild.database().records_of(&books, &retyped)),
        Some("records/column-changed")
    );
    Ok(())
}

#[test]
fn only_the_bases_asked_for_are_carried() -> TestResult {
    let (readings, books, _) = vault()?;
    damage(&readings.database, readings.directory.path(), "records_1")?;

    let mut rebuild = Rebuild::begin(readings.directory.path())?;
    let salvage = rebuild.carry(|base| base.location.path != READINGS)?;

    assert_eq!(carried(&salvage), [(BOOKS, true)]);
    assert!(rebuild.database().base_with_id(&books)?.is_some());
    assert!(rebuild.database().base_with_id(&readings.id)?.is_none());
    Ok(())
}

#[test]
fn no_base_is_carried_when_a_table_they_share_cannot_be_read() -> TestResult {
    for shared in ["counters", "exports", "columns"] {
        let (readings, _, _) = vault()?;
        damage(&readings.database, readings.directory.path(), shared)?;

        let salvage = survey_damaged(readings.directory.path(), |_| true)?;

        assert_eq!(carried(&salvage), [(BOOKS, false), (READINGS, false)], "{shared}");
    }
    Ok(())
}

#[test]
fn a_register_that_cannot_be_read_carries_nothing_and_says_so() -> TestResult {
    let (readings, _, _) = vault()?;
    damage(&readings.database, readings.directory.path(), "bases")?;

    let mut rebuild = Rebuild::begin(readings.directory.path())?;

    assert_eq!(rebuild.carry(|_| true)?, Salvage::RegisterUnreadable);
    assert_eq!(bases(rebuild.database())?, []);

    std::fs::write(database_file(readings.directory.path()), "not a database ".repeat(400))?;
    assert_eq!(
        survey_damaged(readings.directory.path(), |_| true)?,
        Salvage::RegisterUnreadable
    );
    Ok(())
}

#[test]
fn a_column_name_read_from_a_damaged_database_is_checked_before_it_reaches_a_statement() -> TestResult {
    let (readings, _, _) = vault()?;
    readings.database.connection.execute(
        "INSERT INTO columns (base, name, type) VALUES (2, 'x\" TEXT); DROP TABLE bases; --', 'text')",
        [],
    )?;
    damage(&readings.database, readings.directory.path(), "records_1")?;

    let mut rebuild = Rebuild::begin(readings.directory.path())?;
    let salvage = rebuild.carry(|_| true)?;

    assert_eq!(carried(&salvage), [(BOOKS, false), (READINGS, false)]);
    assert_eq!(bases(rebuild.database())?, []);
    Ok(())
}

#[test]
fn nothing_is_salvaged_from_a_database_that_is_not_damaged() -> TestResult {
    let (readings, _, _) = vault()?;
    assert_eq!(
        code(survey_damaged(readings.directory.path(), |_| true)),
        Some("records/database-not-lost")
    );
    let readings = readings.closed()?;
    std::fs::remove_file(database_file(readings.directory.path()))?;
    assert_eq!(
        code(survey_damaged(readings.directory.path(), |_| true)),
        Some("records/database-missing")
    );
    let mut rebuild = Rebuild::begin(readings.directory.path())?;
    assert_eq!(code(rebuild.carry(|_| true)), Some("records/database-missing"));
    Ok(())
}

#[test]
fn a_base_is_added_to_a_sound_database_and_the_others_are_left_alone() -> TestResult {
    let (mut readings, _, declared) = vault()?;
    let before = held(&mut readings.database, &readings.id, &readings.columns)?;
    let id = crate::test_support::base_id("new.base");

    readings.database.add_base(
        NewBase {
            id: &id,
            location: &crate::test_support::location("new.base"),
            role: BaseRole::Primary,
            columns: &declared,
        },
        CopyChanges::default(),
        |_| Ok::<_, RecordsError>(()),
    )?;

    assert_eq!(held(&mut readings.database, &readings.id, &readings.columns)?, before);
    assert_eq!(bases(&readings.database)?.len(), 3);
    Ok(())
}

#[test]
fn a_carried_base_keeps_its_folder_and_takes_another_that_holds_its_records() -> TestResult {
    let (readings, _, _) = vault()?;
    let before = readings.database.record_paths(&readings.id)?;
    damage(&readings.database, readings.directory.path(), "records_2")?;
    let readings = readings.closed()?;

    let mut rebuild = Rebuild::begin(readings.directory.path())?;
    rebuild.carry(|_| true)?;
    assert_eq!(rebuild.database().record_paths(&readings.id)?, before);
    let wider = crate::BaseLocation {
        folder: "memory".to_owned(),
        ..crate::test_support::location(READINGS)
    };
    rebuild.database().relocate(&readings.id, &wider)?;
    rebuild.install(&HostFiles, &readings.id, T1)?;

    let mut live = readings.again()?;
    assert_eq!(live.record_paths(&readings.id)?, before);
    let records = live.records_of(&readings.id, &readings.columns)?;
    assert!(records.export(&path_of("R-007"))?.is_some());
    Ok(())
}

#[test]
fn a_base_whose_table_has_quietly_lost_a_row_is_not_carried() -> TestResult {
    let (readings, _, _) = vault()?;
    lose_last_entries(&readings.database, readings.directory.path(), &["records_1"])?;
    assert_eq!(
        seen(readings.directory.path(), "SELECT * FROM records_1 NOT INDEXED")?,
        1
    );

    let mut rebuild = Rebuild::begin(readings.directory.path())?;
    let salvage = rebuild.carry(|_| true)?;

    assert_eq!(carried(&salvage), [(BOOKS, true), (READINGS, false)]);
    assert_eq!(rebuild.database().base_with_id(&readings.id)?, None);
    Ok(())
}

#[test]
fn a_register_that_has_quietly_lost_a_row_is_not_trusted() -> TestResult {
    let (mut readings, _, declared) = vault()?;
    // Registered last and last by path, so it is the last entry of the table and of the index the register is read by.
    register(
        &mut readings.database,
        "memory/zines.base",
        &declared,
        BaseRole::Primary,
    )?;
    let path_index = "sqlite_autoindex_bases_2";
    lose_last_entries(&readings.database, readings.directory.path(), &["bases", path_index])?;
    assert_eq!(seen(readings.directory.path(), "SELECT * FROM bases ORDER BY path")?, 2);

    assert_eq!(
        survey_damaged(readings.directory.path(), |_| true)?,
        Salvage::RegisterUnreadable
    );
    Ok(())
}
