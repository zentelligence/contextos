use std::error::Error;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use time::macros::datetime;

use super::*;
use crate::DatabaseRole;
use crate::{DatabaseId, NewDatabase, Owner, Record, RecordColumns, RecordDatabase};

type TestResult = Result<(), Box<dyn Error>>;

const T0: OffsetDateTime = datetime!(2026-12-29 10:00 +11);
const T1: OffsetDateTime = datetime!(2026-12-29 10:05 +11);

fn hash_of(text: &str) -> ContentHash {
    ContentHash::from(<[u8; 32]>::from(Sha256::digest(text.as_bytes())))
}

fn record(path: &str, id: &str, state: &str) -> Record {
    let frontmatter: Map<String, Value> = [("id", json!(id)), ("state", json!(state))]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect();
    Record {
        path: path.to_owned(),
        frontmatter,
        body: String::new(),
        content_hash: hash_of(state),
        size: 1,
    }
}

fn database(state: &std::path::Path) -> Result<SqliteRecords, Box<dyn Error>> {
    let columns = json!({"columns": {"state": {"type": "text"}}});
    Ok(SqliteRecords::create(RecordDatabase {
        state_directory: state.to_path_buf(),
        id: DatabaseId::from(NewDatabase {
            base: "memory/a.base",
            at: datetime!(2026-12-29 10:00 +11),
        }),
        owner: Owner {
            base: "memory/a.base".to_owned(),
            folder: "memory/a".to_owned(),
            includes_subfolders: true,
        },
        columns: RecordColumns::try_from(columns.as_object().ok_or("an object")?)?,
        role: DatabaseRole::Primary,
    })?)
}

fn export(records: &SqliteRecords, path: &str, at: OffsetDateTime) -> Result<Export, Box<dyn Error>> {
    Ok(Export {
        revision: records.get(path)?.revision,
        hash: hash_of("note"),
        exported: at,
    })
}

#[test]
fn what_is_left_to_export_is_the_records_ahead_of_their_rows_and_the_rows_without_records() -> TestResult {
    let state = tempfile::tempdir()?;
    let mut records = database(state.path())?;
    records.insert(&record("memory/a/done.md", "a", "1"), T0)?;
    records.insert(&record("memory/a/ahead.md", "b", "1"), T0)?;
    records.insert(&record("memory/a/gone.md", "c", "1"), T0)?;
    for path in ["memory/a/done.md", "memory/a/ahead.md", "memory/a/gone.md"] {
        records.record_export(path, &export(&records, path, T1)?)?;
    }
    records.update(&record("memory/a/ahead.md", "b", "2"), &hash_of("1"), T1)?;
    records.delete("memory/a/gone.md", &hash_of("1"))?;
    records.insert(&record("memory/a/new.md", "d", "1"), T0)?;

    assert_eq!(
        records.pending_exports(Exporting::Every)?,
        ["memory/a/ahead.md", "memory/a/gone.md", "memory/a/new.md"]
    );
    assert_eq!(records.pending_exports(Exporting::Removals)?, ["memory/a/gone.md"]);
    Ok(())
}

#[test]
fn an_export_changes_nothing_about_its_record_and_outlives_it() -> TestResult {
    let state = tempfile::tempdir()?;
    let mut records = database(state.path())?;
    records.insert(&record("memory/a/one.md", "a", "1"), T0)?;
    let before = records.get("memory/a/one.md")?;
    let row = export(&records, "memory/a/one.md", T1)?;

    records.record_export("memory/a/one.md", &row)?;

    assert_eq!(records.get("memory/a/one.md")?, before);
    records.delete("memory/a/one.md", &hash_of("1"))?;
    assert_eq!(records.export("memory/a/one.md")?, Some(row));
    assert_eq!(records.export("memory/a/One.md")?, None, "a note's path is exact");
    records.forget_export("memory/a/one.md")?;
    assert_eq!(records.export("memory/a/one.md")?, None);
    Ok(())
}

#[test]
fn rows_go_with_their_records_when_they_move() -> TestResult {
    let state = tempfile::tempdir()?;
    let mut records = database(state.path())?;
    records.insert(&record("memory/a/old/one.md", "a", "1"), T0)?;
    let row = export(&records, "memory/a/old/one.md", T1)?;
    records.record_export("memory/a/old/one.md", &row)?;

    records.move_record("memory/a/old/one.md", "memory/a/old/two.md")?;
    assert_eq!(records.export("memory/a/old/two.md")?.as_ref(), Some(&row));
    records.move_folder("memory/a/old", "memory/a/new")?;

    assert_eq!(records.export("memory/a/new/two.md")?, Some(row));
    assert_eq!(records.paths_below("memory/a/new")?, ["memory/a/new/two.md"]);
    assert_eq!(records.pending_exports(Exporting::Every)?, Vec::<String>::new());
    Ok(())
}

#[test]
fn what_each_write_asks_of_the_rows_is_answered_from_indexes_the_database_keeps() -> TestResult {
    let state = tempfile::tempdir()?;
    let records = database(state.path())?;
    for sql in [
        pending_sql(Exporting::Every),
        pending_sql(Exporting::Removals),
        crate::copy::COPIES.to_owned(),
    ] {
        let plan = records
            .connection
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?
            .query_map([], |row| row.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // Each row is looked up in the records, neither by reading all of them for it nor by way of an automatic
        // index, which SQLite builds over every record for one statement and then throws away.
        let looked_up =
            |step: &String| !(step.contains("AUTOMATIC") || step.starts_with("SCAN r ") && step.ends_with("LEFT-JOIN"));
        assert!(plan.iter().all(looked_up), "{plan:#?}");
    }
    Ok(())
}

#[test]
fn a_moved_folder_takes_the_rows_of_notes_whose_records_are_gone() -> TestResult {
    let state = tempfile::tempdir()?;
    let mut records = database(state.path())?;
    records.insert(&record("memory/a/old/kept.md", "a", "1"), T0)?;
    records.insert(&record("memory/a/old/gone.md", "b", "1"), T0)?;
    let row = export(&records, "memory/a/old/gone.md", T1)?;
    records.record_export("memory/a/old/gone.md", &row)?;
    records.delete("memory/a/old/gone.md", &hash_of("1"))?;

    records.move_folder("memory/a/old", "memory/a/new")?;

    assert_eq!(records.export("memory/a/new/gone.md")?, Some(row));
    assert_eq!(records.export("memory/a/old/gone.md")?, None);
    assert_eq!(records.pending_exports(Exporting::Removals)?, ["memory/a/new/gone.md"]);
    Ok(())
}
