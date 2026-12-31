use serde_json::json;

use super::*;
use crate::test_support::{Readings, T0, T1, TestResult, code, columns, hash_of, path_of, reading, reading_at};

fn paths(records: &BaseRecords<'_>) -> Result<Vec<String>, RecordsError> {
    Ok(records.entries()?.into_iter().map(|entry| entry.path).collect())
}

#[test]
fn an_id_and_a_path_are_each_taken_once_whatever_their_case() -> TestResult {
    let mut readings = Readings::at_root()?;
    let mut records = readings.records()?;
    records.insert(&reading("R-001", "next"), T0)?;

    assert_eq!(
        code(records.insert(&reading_at("elsewhere.md", "r-001"), T0)),
        Some("records/duplicate-id")
    );
    let same_path = reading_at(&path_of("R-001").to_uppercase(), "R-002");
    assert_eq!(code(records.insert(&same_path, T0)), Some("records/duplicate-path"));
    assert_eq!(records.entries()?.len(), 1);
    Ok(())
}

#[test]
fn a_record_that_does_not_fit_its_columns_is_refused_and_not_stored() -> TestResult {
    let mut readings = Readings::new()?;
    let mut records = readings.records()?;
    let mut undeclared = reading("R-001", "next");
    undeclared.frontmatter.insert("extra".to_owned(), json!("x"));
    let mut no_id = reading("R-001", "next");
    no_id.frontmatter.remove("id");

    assert_eq!(code(records.insert(&undeclared, T0)), Some("io/record-field"));
    assert_eq!(code(records.insert(&no_id, T0)), Some("io/record-field"));
    assert_eq!(records.entries()?, []);
    Ok(())
}

#[test]
fn an_update_replaces_the_whole_record_only_from_the_version_the_caller_read() -> TestResult {
    let mut readings = Readings::new()?;
    let mut records = readings.records()?;
    let first = reading("R-001", "next");
    let second = reading("R-001", "doing");
    records.insert(&first, T0)?;
    records.update(&second, &first.content_hash, T1)?;

    let outdated = records.update(&reading("R-001", "done"), &first.content_hash, T1);
    assert!(matches!(&outdated, Err(RecordsError::Conflict { current, .. }) if *current == second.content_hash));
    assert_eq!(code(outdated), Some("io/conflict"));
    let kept = records.get(&path_of("R-001"))?;
    assert_eq!(kept.record, second);
    assert_eq!((kept.created, kept.modified), (T0, T1));
    assert_eq!(
        code(records.update(&reading("R-404", "done"), &first.content_hash, T1)),
        Some("records/not-found")
    );
    Ok(())
}

#[test]
fn an_update_may_not_take_the_id_of_another_record() -> TestResult {
    let mut readings = Readings::new()?;
    let mut records = readings.records()?;
    let first = reading("R-001", "next");
    records.insert(&first, T0)?;
    records.insert(&reading("R-002", "next"), T0)?;
    let mut taken = first.clone();
    taken.frontmatter.insert("id".to_owned(), json!("R-002"));

    assert_eq!(
        code(records.update(&taken, &first.content_hash, T1)),
        Some("records/duplicate-id")
    );
    assert_eq!(records.get(&first.path)?.record, first);
    Ok(())
}

#[test]
fn every_write_gives_a_record_a_new_revision_even_when_it_restores_earlier_content() -> TestResult {
    let mut readings = Readings::new()?;
    let mut records = readings.records()?;
    let first = reading("R-001", "next");
    let second = reading("R-001", "doing");
    records.insert(&first, T0)?;
    let before = records.get(&first.path)?.revision;
    records.update(&second, &first.content_hash, T0)?;
    records.update(&first, &second.content_hash, T0)?;
    let restored = records.get(&first.path)?.revision;
    assert_ne!(before, restored);

    records.delete(&first.path, &first.content_hash)?;
    records.insert(&first, T0)?;
    let recreated = records.get(&first.path)?.revision;
    assert!(recreated != before && recreated != restored);
    Ok(())
}

#[test]
fn every_change_to_a_record_raises_the_revision_of_its_base_and_a_refused_one_does_not() -> TestResult {
    let mut readings = Readings::at_root()?;
    let revision = |readings: &Readings| -> Result<i64, RecordsError> {
        let found = readings.database.base_with_id(&readings.id)?;
        Ok(found.map_or(-1, |summary| summary.base.revision))
    };
    let first = reading_at("a/one.md", "R-001");
    let mut seen = vec![revision(&readings)?];
    readings.records()?.insert(&first, T0)?;
    seen.push(revision(&readings)?);
    readings.records()?.move_record("a/one.md", "a/two.md")?;
    seen.push(revision(&readings)?);
    readings.records()?.move_folder("a", "b")?;
    seen.push(revision(&readings)?);
    readings.records()?.delete("b/two.md", &first.content_hash)?;
    seen.push(revision(&readings)?);
    readings.records()?.insert(&first, T0)?;
    readings.records()?.delete_paths(&["a/one.md".to_owned()])?;
    seen.push(revision(&readings)?);
    assert_eq!(seen, [0, 1, 2, 3, 4, 6]);

    let refused = readings.records()?.delete("a/one.md", &first.content_hash);
    assert_eq!(code(refused), Some("records/not-found"));
    readings.records()?.delete_paths(&["a/one.md".to_owned()])?;
    assert_eq!(revision(&readings)?, 6);
    Ok(())
}

#[test]
fn a_delete_needs_the_version_the_caller_read_and_leaves_other_records() -> TestResult {
    let mut readings = Readings::new()?;
    let mut records = readings.records()?;
    let first = reading("R-001", "next");
    let second = reading("R-001", "doing");
    records.insert(&first, T0)?;
    records.insert(&reading("R-002", "next"), T0)?;
    records.update(&second, &first.content_hash, T1)?;

    assert_eq!(
        code(records.delete(&first.path, &first.content_hash)),
        Some("io/conflict")
    );
    records.delete(&first.path, &second.content_hash)?;
    assert_eq!(
        code(records.delete(&first.path, &second.content_hash)),
        Some("records/not-found")
    );
    assert_eq!(records.entries()?.len(), 1);
    Ok(())
}

#[test]
fn moving_a_record_changes_only_its_path() -> TestResult {
    let mut readings = Readings::new()?;
    let mut records = readings.records()?;
    let record = reading("R-001", "next");
    records.insert(&record, T0)?;
    records.insert(&reading("R-002", "next"), T0)?;
    let revision = records.get(&record.path)?.revision;

    assert_eq!(
        code(records.move_record(&record.path, &path_of("R-002"))),
        Some("records/duplicate-path")
    );
    records.move_record(&record.path, "memory/readings/2027/r-001.md")?;

    assert_eq!(code(records.get(&record.path)), Some("records/not-found"));
    let moved = records.get("memory/readings/2027/r-001.md")?;
    assert_eq!(
        moved.record,
        Record {
            path: "memory/readings/2027/r-001.md".to_owned(),
            ..record
        }
    );
    assert_eq!((moved.modified, moved.revision), (T0, revision));
    Ok(())
}

#[test]
fn moving_a_folder_moves_every_record_below_it_and_nothing_beside_it_or_nothing_at_all() -> TestResult {
    let mut readings = Readings::at_root()?;
    let mut records = readings.records()?;
    for (id, path) in [
        ("R-001", "a/x_1/r-001.md"),
        ("R-002", "a/x_1/deep/r-002.md"),
        ("R-003", "a/xy1/r-003.md"),
        ("R-004", "a/x_10/r-004.md"),
        ("R-005", "b/deep/r-002.md"),
    ] {
        records.insert(&reading_at(path, id), T0)?;
    }
    let before = paths(&records)?;

    assert_eq!(code(records.move_folder("a/x_1", "b")), Some("records/duplicate-path"));
    assert_eq!(paths(&records)?, before);

    assert_eq!(records.move_folder("a/x_1", "c")?, 2);
    assert_eq!(
        paths(&records)?,
        [
            "a/x_10/r-004.md",
            "a/xy1/r-003.md",
            "b/deep/r-002.md",
            "c/deep/r-002.md",
            "c/r-001.md"
        ]
    );
    Ok(())
}

#[test]
fn a_column_added_to_the_template_is_added_and_existing_records_are_kept() -> TestResult {
    let mut readings = Readings::declaring(columns(&json!({"state": {"type": "text"}}))?)?;
    readings.records()?.insert(&reading("R-001", "next"), T0)?;
    let wider = columns(&json!({"owner": {"type": "text"}, "state": {"type": "text"}}))?;

    let mut records = readings.database.records_of(&readings.id, &wider)?;
    let before = records.get(&path_of("R-001"))?;
    assert_eq!(before.record, reading("R-001", "next"));
    let mut owned = reading("R-001", "next");
    owned.frontmatter.insert("owner".to_owned(), json!("sam"));
    records.update(&owned, &before.record.content_hash, T1)?;
    assert_eq!(records.get(&path_of("R-001"))?.record, owned);
    Ok(())
}

#[test]
fn named_paths_are_removed_together() -> TestResult {
    let mut readings = Readings::new()?;
    let mut records = readings.records()?;
    records.insert(&reading("R-001", "next"), T0)?;
    records.insert(&reading("R-002", "next"), T0)?;

    records.delete_paths(&[path_of("R-001"), path_of("R-002")])?;

    assert_eq!(records.entries()?.len(), 0);
    Ok(())
}

#[test]
fn a_counter_rises_with_every_stored_key_and_never_falls() -> TestResult {
    let mut readings = Readings::new()?;
    let mut records = readings.records()?;
    assert_eq!(records.last_key("R")?, 0);

    records.insert(&reading("R-007", "next"), T0)?;
    records.insert(&reading("R-002", "next"), T0)?;
    records.insert(&reading("r-009", "next"), T0)?;
    for other in ["R-x1", "R-", "notes", "D-004", "R-012-old"] {
        records.insert(&reading(other, "next"), T0)?;
    }

    assert_eq!(records.last_key("R")?, 9);
    assert_eq!(records.last_key("D")?, 4);
    let renamed = Record {
        path: path_of("R-002"),
        ..reading("R-030", "next")
    };
    records.update(&renamed, &reading("R-002", "next").content_hash, T1)?;
    records.delete(&path_of("R-002"), &renamed.content_hash)?;
    assert_eq!(records.last_key("R")?, 30);
    Ok(())
}

#[test]
fn a_refused_record_spends_no_key() -> TestResult {
    let mut readings = Readings::new()?;
    let mut records = readings.records()?;
    records.insert(&reading("R-001", "next"), T0)?;
    let taken = reading_at(&path_of("elsewhere"), "R-001");
    let mut undeclared = reading("R-008", "next");
    undeclared.frontmatter.insert("colour".to_owned(), json!("red"));

    assert_eq!(code(records.insert(&taken, T1)), Some("records/duplicate-id"));
    assert_eq!(code(records.insert(&undeclared, T1)), Some("io/record-field"));
    assert_eq!(records.last_key("R")?, 1);
    Ok(())
}

/// The names of the columns the table of the base of readings has.
fn table_columns(readings: &Readings) -> Result<Vec<String>, rusqlite::Error> {
    readings
        .database
        .connection
        .prepare("SELECT name FROM pragma_table_info('records_1')")?
        .query_map([], |row| row.get(0))?
        .collect()
}

#[test]
fn a_write_adds_the_columns_it_needs_with_the_record_or_not_at_all() -> TestResult {
    let mut readings = Readings::declaring(columns(&json!({"state": {"type": "text"}}))?)?;
    let wide = columns(&json!({"state": {"type": "text"}, "owner": {"type": "text"}}))?;
    let first = reading("R-001", "next");
    readings.records()?.insert(&first, T0)?;
    let before = table_columns(&readings)?;
    // Another connection, which read the table before the column was there and reads it again afterwards.
    let mut elsewhere = readings.again()?;
    let reader = elsewhere.records_of(&readings.id, &wide)?;
    assert_eq!(reader.get(&first.path)?.record, first);
    let taken = reading_at(&path_of("R-002"), "R-001");

    let mut records = readings.database.records_of(&readings.id, &wide)?;
    assert_eq!(code(records.insert(&taken, T1)), Some("records/duplicate-id"));
    let outdated = records.update(&first, &hash_of("another version"), T1);
    assert_eq!(code(outdated), Some("io/conflict"));
    assert_eq!(table_columns(&readings)?, before);

    let mut owned = reading("R-002", "next");
    owned.frontmatter.insert("owner".to_owned(), json!("sam"));
    let mut records = readings.database.records_of(&readings.id, &wide)?;
    records.insert(&owned, T1)?;
    assert_eq!(records.get(&owned.path)?.record, owned);
    assert_eq!(reader.get(&owned.path)?.record, owned);
    assert_eq!(records.get(&first.path)?.record, first);
    Ok(())
}

#[test]
fn a_column_another_writer_added_and_this_template_lacks_refuses_the_write() -> TestResult {
    let narrow = columns(&json!({"state": {"type": "text"}}))?;
    let mut readings = Readings::declaring(narrow.clone())?;
    let wide = columns(&json!({"state": {"type": "text"}, "owner": {"type": "text"}}))?;
    let mut elsewhere = readings.again()?;
    let mut behind = elsewhere.records_of(&readings.id, &narrow)?;
    readings
        .database
        .records_of(&readings.id, &wide)?
        .insert(&reading("R-001", "next"), T0)?;

    let refused = behind.insert(&reading("R-002", "next"), T1);

    assert_eq!(code(refused), Some("records/column-changed"));
    Ok(())
}

#[test]
fn a_delete_of_several_records_that_fails_part_way_removes_none() -> TestResult {
    let mut readings = Readings::new()?;
    let mut records = readings.records()?;
    records.insert(&reading("R-001", "next"), T0)?;
    records.insert(&reading("R-002", "next"), T0)?;
    readings.database.connection.execute_batch(
        "CREATE TRIGGER refuses BEFORE DELETE ON records_1 WHEN OLD.id = 'R-002' \
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )?;
    let mut records = readings.records()?;

    let deleted = records.delete_paths(&[path_of("R-001"), path_of("R-002")]);

    assert_eq!(code(deleted), Some("records/storage"));
    assert_eq!(paths(&records)?, [path_of("R-001"), path_of("R-002")]);
    Ok(())
}
