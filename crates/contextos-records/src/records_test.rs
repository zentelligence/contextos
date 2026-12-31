use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rusqlite::trace::{TraceEvent, TraceEventCodes};
use rusqlite::{StatementStatus, params_from_iter};
use serde_json::{Value, json};

use super::*;
use crate::test_support::{
    READINGS, Readings, T0, T1, TestResult, code, columns, hash_of, location, path_of, reading, reading_at, register,
};
use crate::{BaseLocation, BaseRole};

#[test]
fn a_record_comes_back_from_a_reopened_database_with_every_value_and_type_it_was_given() -> TestResult {
    let mut readings = Readings::new()?;
    let record = Record {
        frontmatter: crate::test_support::object(json!({
            "id": "R-001", "type": "reading", "title": "It's \"quoted\"; -- ☃", "status": "new", "tags": ["a", "b"],
            "aliases": [], "summary": "", "state": "next", "count": i64::MIN, "ratio": 2, "open": false,
            "due": "2026-12-29", "depends-on": ["[[r-002]]"],
        })),
        body: "# Heading\n\nText with \0 and ☃\n".to_owned(),
        ..reading("R-001", "next")
    };
    readings.records()?.insert(&record, T0)?;

    let mut reopened = readings.again()?;
    let records = reopened.records_of(&readings.id, &readings.columns)?;
    let stored = records.get(&path_of("R-001"))?;

    assert_eq!(stored.record, record);
    assert_eq!((stored.created, stored.modified), (T0, T0));
    assert_eq!(records.records_under("memory/readings", true)?, [stored]);
    Ok(())
}

#[test]
fn whole_and_fractional_numbers_keep_their_kind() -> TestResult {
    let mut readings = Readings::new()?;
    let mut records = readings.records()?;
    for (id, ratio) in [("R-001", json!(2)), ("R-002", json!(2.0)), ("R-003", json!(0.1))] {
        let mut record = reading(id, "next");
        record.frontmatter.insert("ratio".to_owned(), ratio.clone());
        records.insert(&record, T0)?;
        assert_eq!(records.get(&path_of(id))?.record.frontmatter.get("ratio"), Some(&ratio));
    }
    Ok(())
}

#[test]
fn a_null_field_is_stored_as_unset() -> TestResult {
    let mut readings = Readings::new()?;
    let mut records = readings.records()?;
    let mut with_null = reading("R-001", "next");
    with_null.frontmatter.insert("due".to_owned(), Value::Null);

    records.insert(&with_null, T0)?;

    assert_eq!(records.get(&path_of("R-001"))?.record, reading("R-001", "next"));
    Ok(())
}

#[test]
fn records_are_listed_by_path_without_reading_their_bodies() -> TestResult {
    let mut readings = Readings::new()?;
    let mut records = readings.records()?;
    for id in ["R-999", "R-1000", "R-002"] {
        records.insert(&reading(id, "next"), T0)?;
    }
    let listed = records.entries()?;
    let paths: Vec<_> = listed.iter().map(|entry| entry.path.as_str()).collect();
    assert_eq!(paths, [path_of("R-002"), path_of("R-1000"), path_of("R-999")]);
    let first = listed.first().ok_or("nothing listed")?;
    assert_eq!((first.size, first.modified), (64, T0));
    assert_eq!(first.content_hash, hash_of("R-002 next"));
    Ok(())
}

#[test]
fn a_folder_is_read_with_or_without_its_subfolders_and_nothing_beside_it() -> TestResult {
    let mut readings = Readings::at_root()?;
    let mut records = readings.records()?;
    // `%` and `_` stand for other characters in a pattern, and only for themselves in a path.
    for (id, path) in [
        ("R-001", "a/x_%/one.md"),
        ("R-002", "a/x_%/deep/two.md"),
        ("R-003", "a/x_%.md"),
        ("R-004", "a/x_%0/four.md"),
        ("R-005", "a/X_%/five.md"),
        ("R-006", "a/xyz/six.md"),
        ("R-007", "root.md"),
    ] {
        records.insert(&reading_at(path, id), T0)?;
    }
    let under = |folder: &str, subfolders: bool| -> Result<Vec<String>, RecordsError> {
        let found = records.records_under(folder, subfolders)?;
        Ok(found.into_iter().map(|stored| stored.record.path).collect())
    };

    assert_eq!(under("a/x_%", true)?, ["a/x_%/deep/two.md", "a/x_%/one.md"]);
    assert_eq!(under("a/x_%", false)?, ["a/x_%/one.md"]);
    assert_eq!(under("a", false)?, ["a/x_%.md"]);
    assert_eq!(under("", false)?, ["root.md"]);
    assert_eq!(under("", true)?.len(), 7);
    assert_eq!(under("a/x", true)?, [] as [String; 0]);
    Ok(())
}

#[test]
fn a_folder_of_records_is_read_by_one_statement_however_many_it_holds() -> TestResult {
    let mut readings = Readings::new()?;
    for number in 0..50 {
        readings
            .records()?
            .insert(&reading(&format!("R-{number}"), "next"), T0)?;
    }
    let run = Arc::new(AtomicUsize::new(0));
    let of_records = Arc::new(AtomicUsize::new(0));
    let (counted, counted_of_records) = (Arc::clone(&run), Arc::clone(&of_records));
    readings.database.connection.trace_v2(
        TraceEventCodes::SQLITE_TRACE_STMT,
        Some(move |event: TraceEvent<'_>| {
            counted.fetch_add(1, Ordering::SeqCst);
            if matches!(event, TraceEvent::Stmt(_, sql) if sql.contains("FROM records_")) {
                counted_of_records.fetch_add(1, Ordering::SeqCst);
            }
        }),
    )?;
    let records = readings.records()?;
    for subfolders in [true, false] {
        run.store(0, Ordering::SeqCst);
        of_records.store(0, Ordering::SeqCst);

        let found = records.records_under("memory/readings/2026", subfolders)?;

        // Besides the records: the folder, and the transaction that reads both from one state.
        assert_eq!(
            (
                found.len(),
                of_records.load(Ordering::SeqCst),
                run.load(Ordering::SeqCst)
            ),
            (50, 1, 4)
        );
    }
    Ok(())
}

#[test]
fn a_statement_is_compiled_once_and_stays_right_after_a_column_is_added() -> TestResult {
    let mut readings = Readings::declaring(columns(&json!({"state": {"type": "text"}}))?)?;
    let wide = columns(&json!({"state": {"type": "text"}, "owner": {"type": "text"}}))?;
    let first = reading("R-001", "next");
    readings.records()?.insert(&first, T0)?;
    let sql = {
        let records = readings.database.records_of(&readings.id, &wide)?;
        assert_eq!(records.get(&first.path)?.record, first);
        records.selecting("WHERE _path = ?")
    };
    let mut owned = first.clone();
    owned.frontmatter.insert("owner".to_owned(), json!("sam"));
    let mut records = readings.database.records_of(&readings.id, &wide)?;
    records.update(&owned, &first.content_hash, T1)?;

    assert_eq!(records.get(&first.path)?.record, owned);
    let under = records.records_under("memory/readings", true)?;
    assert_eq!(under.first().map(|stored| &stored.record), Some(&owned));
    let statement = readings.database.connection.prepare_cached(&sql)?;
    // A statement compiled afresh would never have run. This one ran for both reads, and SQLite compiled it again only
    // once, for the column, counting the start it then made over as another run.
    assert!(statement.get_status(StatementStatus::Run) >= 2);
    assert_eq!(statement.get_status(StatementStatus::RePrepare), 1);
    Ok(())
}

#[test]
fn every_record_stored_reuses_the_statements_of_the_last() -> TestResult {
    let mut readings = Readings::new()?;
    for number in 0..20 {
        readings
            .records()?
            .insert(&reading(&format!("R-{number}"), "next"), T0)?;
    }

    let statement = readings
        .database
        .connection
        .prepare_cached("UPDATE bases SET revision = revision + 1 WHERE id = ? RETURNING revision")?;

    assert_eq!(statement.get_status(StatementStatus::Run), 20);
    Ok(())
}

#[test]
fn a_column_removed_or_retyped_is_refused_and_its_values_are_kept() -> TestResult {
    let original = columns(&json!({"state": {"type": "text"}, "due": {"type": "text"}}))?;
    let mut readings = Readings::declaring(original)?;
    readings.records()?.insert(&reading("R-001", "next"), T0)?;

    for changed in [
        json!({"due": {"type": "text"}}),
        json!({"state": {"type": "integer"}, "due": {"type": "text"}}),
        json!({"state": {"type": "text"}, "due": {"type": "date"}}),
    ] {
        let declared = columns(&changed)?;
        let opened = readings.database.records_of(&readings.id, &declared);
        assert_eq!(code(opened), Some("records/column-changed"), "{changed}");
    }
    let kept = readings.records()?.get(&path_of("R-001"))?;
    assert_eq!(kept.record, reading("R-001", "next"));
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
fn reading_a_database_never_adds_a_column_so_a_misspelt_one_can_be_put_right() -> TestResult {
    let mut readings = Readings::declaring(columns(&json!({"state": {"type": "text"}}))?)?;
    readings.records()?.insert(&reading("R-001", "next"), T0)?;
    let before = table_columns(&readings)?;
    let misspelt = columns(&json!({"state": {"type": "text"}, "onwer": {"type": "text"}}))?;

    let records = readings.database.records_of(&readings.id, &misspelt)?;
    assert_eq!(records.get(&path_of("R-001"))?.record, reading("R-001", "next"));
    assert_eq!(records.entries()?.len(), 1);
    assert_eq!(records.records_under("memory/readings", true)?.len(), 1);

    assert_eq!(table_columns(&readings)?, before);
    let righted = columns(&json!({"state": {"type": "text"}, "owner": {"type": "text"}}))?;
    readings.database.records_of(&readings.id, &righted)?;
    Ok(())
}

#[test]
fn only_the_records_at_below_and_above_a_path_are_found() -> TestResult {
    let mut readings = Readings::new()?;
    let mut records = readings.records()?;
    for (id, path) in [
        ("R-001", "memory/readings/a_%/one.md"),
        ("R-002", "memory/readings/ab/two.md"),
        ("R-003", "memory/readings/a_%.md"),
        ("R-004", "memory/readings/A_%/upper.md"),
    ] {
        records.insert(&reading_at(path, id), T0)?;
    }
    let around = |path: &str| {
        records.paths_around(path).map(|mut paths| {
            paths.sort();
            paths
        })
    };

    assert_eq!(around("memory/readings/a_%")?, ["memory/readings/a_%/one.md"]);
    assert_eq!(around("memory/readings/a_%.md")?, ["memory/readings/a_%.md"]);
    assert_eq!(around("memory/readings/a_%.md/part.md")?, ["memory/readings/a_%.md"]);
    assert_eq!(around("memory/readings/A_%.md")?, [] as [String; 0]);
    assert_eq!(around("memory/readings/a")?, [] as [String; 0]);
    assert_eq!(around("notes/plain.md")?, [] as [String; 0]);
    assert_eq!(around("")?.len(), 4);
    Ok(())
}

#[test]
fn the_records_around_a_path_are_searched_for_rather_than_scanned() -> TestResult {
    let mut readings = Readings::new()?;
    let records = readings.records()?;
    for (query, values) in [
        (at_path(&records.table), vec!["a"]),
        (below_folder(&records.table), vec!["a/", "a0"]),
    ] {
        let plan: String = records.connection.query_row(
            &format!("EXPLAIN QUERY PLAN {query}"),
            params_from_iter(values),
            |row| row.get(3),
        )?;
        assert!(plan.starts_with("SEARCH"), "{plan}");
    }
    Ok(())
}

#[test]
fn one_base_never_reads_or_changes_the_records_of_another() -> TestResult {
    let mut readings = Readings::at_root()?;
    // The second base has the same folder, paths, ids, and prefixes, and a column of its own.
    let other_columns = columns(&json!({"state": {"type": "text"}, "shelf": {"type": "text"}}))?;
    let other = register(&mut readings.database, "other.base", &other_columns, BaseRole::Primary)?;
    let root = BaseLocation {
        folder: String::new(),
        ..location("other.base")
    };
    readings.database.relocate(&other, &root)?;
    let first = reading("R-007", "next");
    readings.records()?.insert(&first, T0)?;
    let export = crate::Export {
        revision: 1,
        hash: hash_of("note"),
        exported: T0,
    };
    readings.records()?.record_export(&first.path, &export)?;

    let mut records = readings.database.records_of(&other, &other_columns)?;
    assert_eq!(code(records.get(&first.path)), Some("records/not-found"));
    assert_eq!(records.records_under("", true)?, []);
    assert_eq!(records.paths_around("")?, [] as [String; 0]);
    assert_eq!(records.paths_below("memory")?, [] as [String; 0]);
    assert_eq!(records.export(&first.path)?, None);
    assert_eq!(records.last_key("R")?, 0);
    assert_eq!(
        code(records.delete(&first.path, &first.content_hash)),
        Some("records/not-found")
    );
    assert_eq!(
        code(records.update(&first, &first.content_hash, T1)),
        Some("records/not-found")
    );
    assert_eq!(
        code(records.move_record(&first.path, "elsewhere.md")),
        Some("records/not-found")
    );
    records.delete_paths(std::slice::from_ref(&first.path))?;
    records.forget_export(&first.path)?;
    assert_eq!(records.move_folder("memory", "moved")?, 0);
    let mut same = reading("R-007", "done");
    same.frontmatter.insert("shelf".to_owned(), json!("top"));
    records.insert(&same, T1)?;
    records.move_folder("memory", "moved")?;

    let records = readings.records()?;
    assert_eq!(records.get(&first.path)?.record, first);
    assert_eq!(records.export(&first.path)?, Some(export));
    assert_eq!(records.last_key("R")?, 7);
    let held: Vec<_> = records
        .connection
        .prepare("SELECT name FROM pragma_table_info('records_1') WHERE name = 'shelf'")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(held, [] as [String; 0]);
    assert_eq!(records.base, READINGS);
    Ok(())
}

#[test]
fn a_stored_value_of_another_type_is_an_error_rather_than_a_field_left_unset() -> TestResult {
    let mut readings = Readings::new()?;
    readings.records()?.insert(&reading("R-001", "next"), T0)?;
    // A number column takes any value SQLite has, so only tampering from outside can put text there.
    readings
        .database
        .connection
        .execute("UPDATE records_1 SET ratio = 'much'", [])?;

    let records = readings.records()?;

    assert_eq!(code(records.get(&path_of("R-001"))), Some("records/storage"));
    assert_eq!(
        code(records.records_under("memory/readings", true)),
        Some("records/storage")
    );
    Ok(())
}
