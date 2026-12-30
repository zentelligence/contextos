use std::sync::{Arc, Mutex, PoisonError};

use rusqlite::trace::{TraceEvent, TraceEventCodes};
use serde_json::json;

use super::*;
use crate::test_support::{
    READINGS, Readings, T0, TestResult, base_id, bases, code, columns, damage, location, path_of, reading, register,
};

#[test]
fn a_base_is_found_by_its_id_and_by_its_path_and_listed_with_what_it_holds() -> TestResult {
    let mut readings = Readings::new()?;
    let declared = columns(&json!({"state": {"type": "text"}}))?;
    let books = register(&mut readings.database, "books.base", &declared, BaseRole::Copy)?;
    let empty = BaseSummary {
        base: RegisteredBase {
            id: books.clone(),
            location: location("books.base"),
            role: BaseRole::Copy,
            revision: 0,
        },
        holds_records: false,
        counted_keys: false,
    };
    assert_eq!(readings.database.base_with_id(&books)?, Some(empty.clone()));
    assert_eq!(readings.database.base_at("books.base")?, Some(empty.clone()));
    assert_eq!(readings.database.base_at("Books.base")?, None);
    assert_eq!(readings.database.base_with_id(&base_id("none.base"))?, None);

    readings.records()?.insert(&reading("R-001", "next"), T0)?;

    let listed = bases(&readings.database)?;
    let told: Vec<_> = listed
        .iter()
        .map(|summary| {
            (
                summary.base.location.path.as_str(),
                summary.base.role,
                summary.holds_records,
                summary.counted_keys,
            )
        })
        .collect();
    assert_eq!(
        told,
        [
            ("books.base", BaseRole::Copy, false, false),
            (READINGS, BaseRole::Primary, true, true)
        ]
    );

    // A base whose records are all gone still has its counted keys to lose.
    readings.records()?.delete_paths(&[path_of("R-001")])?;
    let left = readings.database.base_at(READINGS)?.ok_or("not registered")?;
    assert_eq!((left.holds_records, left.counted_keys), (false, true));
    Ok(())
}

#[test]
fn an_id_and_a_path_are_each_registered_once_and_a_refusal_leaves_no_table() -> TestResult {
    let mut readings = Readings::new()?;
    let declared = readings.columns.clone();
    for (id, path) in [(readings.id.clone(), "other.base"), (base_id("other.base"), READINGS)] {
        let refused = readings.database.register(NewBase {
            id: &id,
            location: &location(path),
            role: BaseRole::Primary,
            columns: &declared,
        });
        assert_eq!(code(refused), Some("records/base-registered"), "{path}");
    }
    let tables: i64 = readings.database.connection.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name LIKE 'records%'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(tables, 1);
    Ok(())
}

#[test]
fn a_renamed_base_keeps_its_records_under_its_new_path_and_folder() -> TestResult {
    let mut readings = Readings::new()?;
    readings.records()?.insert(&reading("R-001", "next"), T0)?;
    // Its records are at memory/readings/2026, which the wider folder holds too.
    let moved = BaseLocation {
        path: "moved.base".to_owned(),
        folder: "memory".to_owned(),
        includes_subfolders: true,
    };

    readings.database.relocate(&readings.id, &moved)?;

    let found = readings.database.base_at("moved.base")?.ok_or("not found")?;
    assert_eq!((&found.base.id, &found.base.location), (&readings.id, &moved));
    assert_eq!(readings.database.base_at(READINGS)?, None);
    assert_eq!(
        readings.records()?.get(&path_of("R-001"))?.record,
        reading("R-001", "next")
    );
    Ok(())
}

#[test]
fn a_base_is_not_moved_onto_another_and_an_unknown_one_is_not_moved() -> TestResult {
    let mut readings = Readings::new()?;
    let declared = readings.columns.clone();
    register(&mut readings.database, "books.base", &declared, BaseRole::Primary)?;

    let onto = readings.database.relocate(&readings.id, &location("books.base"));
    let unknown = readings.database.relocate(&base_id("none.base"), &location("x.base"));

    assert_eq!(code(onto), Some("records/base-registered"));
    assert_eq!(code(unknown), Some("records/base-missing"));
    assert!(readings.database.base_at(READINGS)?.is_some());
    Ok(())
}

#[test]
fn relocating_a_base_where_it_already_is_writes_nothing() -> TestResult {
    let mut readings = Readings::new()?;
    let watcher = readings.again()?;
    let before = watcher.data_version()?;

    readings.database.relocate(&readings.id, &location(READINGS))?;

    assert_eq!(watcher.data_version()?, before);
    Ok(())
}

#[test]
fn a_change_made_through_another_connection_is_noticed_and_ones_own_is_not() -> TestResult {
    let mut readings = Readings::new()?;
    let watcher = readings.again()?;
    let own = readings.database.data_version()?;
    let before = watcher.data_version()?;

    readings.records()?.insert(&reading("R-001", "next"), T0)?;

    assert_ne!(watcher.data_version()?, before);
    assert_eq!(readings.database.data_version()?, own);
    Ok(())
}

#[test]
fn an_unregistered_id_has_no_records_and_no_paths() -> TestResult {
    let mut readings = Readings::new()?;
    let unknown = base_id("none.base");
    let declared = readings.columns.clone();

    assert_eq!(
        code(readings.database.records_of(&unknown, &declared)),
        Some("records/base-missing")
    );
    assert_eq!(
        code(readings.database.record_paths(&unknown)),
        Some("records/base-missing")
    );
    assert_eq!(
        code(readings.database.reset_copy(&unknown, &declared)),
        Some("records/base-missing")
    );
    Ok(())
}

#[test]
fn the_paths_of_a_base_are_told_whatever_its_columns_are() -> TestResult {
    let mut readings = Readings::new()?;
    readings.records()?.insert(&reading("R-002", "next"), T0)?;
    readings.records()?.insert(&reading("R-001", "next"), T0)?;

    assert_eq!(
        readings.database.record_paths(&readings.id)?,
        [path_of("R-001"), path_of("R-002")]
    );
    Ok(())
}

#[test]
fn the_register_alone_is_read_without_looking_into_any_bases_records() -> TestResult {
    let mut readings = Readings::new()?;
    readings.records()?.insert(&reading("R-001", "next"), T0)?;
    let run = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&run);
    readings.database.connection.trace_v2(
        TraceEventCodes::SQLITE_TRACE_STMT,
        Some(move |event: TraceEvent<'_>| {
            if let TraceEvent::Stmt(_, sql) = event {
                kept.lock().unwrap_or_else(PoisonError::into_inner).push(sql.to_owned());
            }
        }),
    )?;

    let registered = readings.database.registered()?;

    let statements = run.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(registered.len(), 1);
    assert_eq!(statements.len(), 1, "{statements:#?}");
    let held = readings.database.holdings(&readings.id)?;
    assert_eq!((held.holds_records, held.counted_keys), (true, true));
    Ok(())
}

#[test]
fn a_folder_that_does_not_hold_every_record_never_becomes_the_registered_one() -> TestResult {
    let mut readings = Readings::new()?;
    readings.records()?.insert(&reading("R-001", "next"), T0)?;
    let held = location(READINGS);
    let elsewhere = [
        ("memory/library", true),
        // A sibling whose name the folder's begins with.
        ("memory/reading", true),
        // The records are a level below this one, which it no longer includes.
        ("memory/readings", false),
        ("memory/Readings", true),
    ];
    for (turn, (folder, includes_subfolders)) in elsewhere.into_iter().enumerate() {
        let moved = BaseLocation {
            path: format!("moved-{turn}.base"),
            folder: folder.to_owned(),
            includes_subfolders,
        };

        readings.database.relocate(&readings.id, &moved)?;

        let found = readings
            .database
            .base_at(&moved.path)?
            .ok_or("the path was not recorded")?;
        assert_eq!(
            (
                found.base.location.folder.as_str(),
                found.base.location.includes_subfolders
            ),
            (held.folder.as_str(), held.includes_subfolders),
            "{folder}"
        );
    }
    // A folder that holds them all is taken, deeper or shallower.
    let narrower = BaseLocation {
        path: "narrower.base".to_owned(),
        folder: "memory/readings/2026".to_owned(),
        includes_subfolders: false,
    };
    readings.database.relocate(&readings.id, &narrower)?;
    let found = readings.database.base_at("narrower.base")?.ok_or("not found")?;
    assert_eq!(found.base.location, narrower);
    Ok(())
}

#[test]
fn a_base_whose_record_paths_cannot_be_read_takes_its_new_path_and_keeps_its_folder() -> TestResult {
    let mut readings = Readings::new()?;
    readings.records()?.insert(&reading("R-001", "next"), T0)?;
    let number: i64 = readings
        .database
        .connection
        .query_row("SELECT id FROM bases", [], |row| row.get(0))?;
    damage(
        &readings.database,
        readings.directory.path(),
        &format!("records_{number}"),
    )?;
    let mut database = readings.again()?;
    let moved = BaseLocation {
        path: "moved.base".to_owned(),
        folder: "memory".to_owned(),
        includes_subfolders: true,
    };

    database.relocate(&readings.id, &moved)?;

    let found = database.registered()?;
    assert_eq!(found[0].location.path, "moved.base");
    assert_eq!(found[0].location.folder, location(READINGS).folder);
    Ok(())
}

#[test]
fn emptying_one_copy_leaves_every_other_base_whole() -> TestResult {
    let mut readings = Readings::new()?;
    let declared = columns(&json!({"state": {"type": "text"}}))?;
    let books = register(&mut readings.database, "books.base", &declared, BaseRole::Copy)?;
    let first = reading("R-007", "next");
    let mut records = readings.records()?;
    records.insert(&first, T0)?;
    records.record_export(
        &first.path,
        &crate::Export {
            revision: 1,
            hash: crate::test_support::hash_of("note"),
            exported: T0,
        },
    )?;
    let held = (records.last_key("R")?, records.export(&first.path)?);

    let retyped = columns(&json!({"state": {"type": "integer"}}))?;
    readings.database.reset_copy(&books, &retyped)?;

    let mut records = readings.records()?;
    assert_eq!((records.last_key("R")?, records.export(&first.path)?), held);
    // The columns are still noted as held, so a write does not try to add them again.
    records.insert(&reading("R-008", "next"), T0)?;
    Ok(())
}
