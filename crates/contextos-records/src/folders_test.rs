use std::sync::{Arc, Mutex, PoisonError};

use rusqlite::trace::{TraceEvent, TraceEventCodes};

use super::*;
use crate::BaseRole;
use crate::test_support::{Readings, T0, TestResult, reading, reading_at, register};

const SHELF: &str = "memory/shelf.base";

/// The statements a read of both bases runs, with `count` records in each, and how many records it found in each.
fn statements_reading(count: usize) -> Result<(Vec<String>, Vec<usize>), Box<dyn std::error::Error>> {
    let mut readings = Readings::new()?;
    let shelf = register(&mut readings.database, SHELF, &readings.columns, BaseRole::Primary)?;
    for number in 0..count {
        let id = format!("R-{number:03}");
        readings.records()?.insert(&reading(&id, "next"), T0)?;
        readings
            .database
            .records_of(&shelf, &readings.columns)?
            .insert(&reading_at(&format!("memory/shelf/{number}.md"), &id), T0)?;
    }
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
    let reads = [
        FolderRead {
            id: &readings.id,
            columns: &readings.columns,
            folder: "memory/readings",
            includes_subfolders: true,
        },
        FolderRead {
            id: &shelf,
            columns: &readings.columns,
            folder: "memory/shelf",
            includes_subfolders: false,
        },
    ];

    let found = readings.database.read_folders(&reads)?;

    let sizes = found
        .into_iter()
        .map(|records| records.map(|records| records.len()))
        .collect::<Result<_, _>>()?;
    let statements = run.lock().unwrap_or_else(PoisonError::into_inner).clone();
    Ok((statements, sizes))
}

#[test]
fn reading_folders_of_several_bases_takes_the_same_statements_however_many_records_they_hold() -> TestResult {
    let (few, found_few) = statements_reading(1)?;
    let (many, found_many) = statements_reading(40)?;

    assert_eq!((found_few, found_many), (vec![1, 1], vec![40, 40]));
    assert_eq!(few.len(), many.len(), "{many:#?}");
    let selects = many.iter().filter(|sql| sql.contains("FROM records_")).count();
    assert_eq!(selects, 2, "one statement for each base: {many:#?}");
    assert!(many.first().is_some_and(|sql| sql.starts_with("BEGIN")), "{many:#?}");
    assert!(many.last().is_some_and(|sql| sql.starts_with("COMMIT")), "{many:#?}");
    Ok(())
}

#[test]
fn a_listing_reads_the_records_directly_in_a_folder_and_only_names_those_deeper() -> TestResult {
    let mut readings = Readings::at_root()?;
    for path in [
        "memory/readings/one.md",
        "memory/readings/shelf/two.md",
        "memory/readings/shelf/top/three.md",
        "memory/readings-old/four.md",
    ] {
        readings.records()?.insert(&reading_at(path, path), T0)?;
    }
    let listed = |readings: &mut Readings, folder: &str, includes_subfolders: bool| {
        let read = FolderRead {
            id: &readings.id,
            columns: &readings.columns,
            folder,
            includes_subfolders,
        };
        let listed = readings.database.list_folders(&[read])?.pop().ok_or("no answer")??;
        let records: Vec<String> = listed.records.into_iter().map(|stored| stored.record.path).collect();
        Ok::<_, Box<dyn std::error::Error>>((records, listed.deeper))
    };
    let deeper = [
        "memory/readings/shelf/top/three.md".to_owned(),
        "memory/readings/shelf/two.md".to_owned(),
    ];

    assert_eq!(
        listed(&mut readings, "memory/readings", true)?,
        (vec!["memory/readings/one.md".to_owned()], deeper.to_vec())
    );
    assert_eq!(
        listed(&mut readings, "memory/readings", false)?,
        (vec!["memory/readings/one.md".to_owned()], Vec::new())
    );
    let (records, below) = listed(&mut readings, "memory", true)?;
    assert_eq!((records.len(), below.len()), (0, 4));
    let (records, below) = listed(&mut readings, "", true)?;
    assert_eq!((records.len(), below.len()), (0, 4));
    Ok(())
}
