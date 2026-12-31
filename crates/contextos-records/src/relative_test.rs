use super::*;
use crate::test_support::{READINGS, Readings, T0, TestResult, code, hash_of, location, reading_at, register};
use crate::{BaseRole, CopyChanges, Export, NoteCopy};

const FOLDER: &str = "memory/readings";

/// Readings at each depth, with a nested folder bearing its parent's name, which a rewrite must not trip over.
const PATHS: [&str; 4] = [
    "memory/readings/memory/readings/one.md",
    "memory/readings/one.md",
    "memory/readings/readings/one.md",
    "memory/readings/shelf/two.md",
];

fn filled(paths: &[&str]) -> Result<Readings, Box<dyn std::error::Error>> {
    let mut readings = Readings::new()?;
    for (number, path) in paths.iter().enumerate() {
        let id = format!("R-{number:03}");
        readings.records()?.insert(&reading_at(path, &id), T0)?;
        let mut records = readings.records()?;
        let export = Export {
            revision: records.get(path)?.revision,
            hash: hash_of("note"),
            exported: T0,
        };
        records.record_export(path, &export)?;
    }
    Ok(readings)
}

/// Every path as the raw tables hold it: those of the records, then those of the generated notes.
fn stored(readings: &Readings) -> Result<(Vec<String>, Vec<String>), rusqlite::Error> {
    let column = |sql: &str| {
        readings
            .database
            .connection
            .prepare(sql)?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()
    };
    Ok((
        column("SELECT _path FROM records_1 ORDER BY _path COLLATE BINARY")?,
        column("SELECT path FROM exports WHERE base = 1 ORDER BY path")?,
    ))
}

fn folder_of(readings: &Readings) -> Result<(String, bool), Box<dyn std::error::Error>> {
    let found = readings.database.base_with_id(&readings.id)?.ok_or("not registered")?;
    Ok((found.base.location.folder, found.base.location.includes_subfolders))
}

/// What the API says the base holds: the paths of its records, and of those with a generated note.
fn told(readings: &mut Readings) -> Result<(Vec<String>, Vec<String>), RecordsError> {
    let paths = readings.database.record_paths(&readings.id)?;
    let records = readings.records()?;
    let mut noted = Vec::new();
    for path in &paths {
        if records.export(path)?.is_some() {
            noted.push(path.clone());
        }
    }
    Ok((paths, noted))
}

fn move_to(readings: &mut Readings, folder: &str, includes_subfolders: bool) -> Result<(), RecordsError> {
    let moved = BaseLocation {
        folder: folder.to_owned(),
        includes_subfolders,
        ..location(READINGS)
    };
    readings.database.relocate(&readings.id, &moved)
}

#[test]
fn the_tables_hold_only_the_part_of_each_path_below_the_bases_folder() -> TestResult {
    let readings = filled(&PATHS)?;
    let below = ["memory/readings/one.md", "one.md", "readings/one.md", "shelf/two.md"];

    assert_eq!(
        stored(&readings)?,
        (below.map(String::from).to_vec(), below.map(String::from).to_vec())
    );
    Ok(())
}

#[test]
fn a_record_outside_its_bases_folder_is_never_stored_or_moved_there() -> TestResult {
    let mut readings = filled(&PATHS)?;
    let before = stored(&readings)?;
    let held = PATHS[1];
    for outside in [
        "memory/elsewhere/one.md",
        "memory/readings-old/one.md",
        "memory/Readings/nine.md",
        "memory/readings",
        "one.md",
    ] {
        let mut records = readings.records()?;
        let inserted = records.insert(&reading_at(outside, "R-900"), T0);
        assert_eq!(code(inserted), Some("records/outside-folder"), "{outside}");
        let moved = records.move_record(held, outside);
        assert_eq!(code(moved), Some("records/outside-folder"), "{outside}");
        let export = Export {
            revision: 1,
            hash: hash_of("note"),
            exported: T0,
        };
        assert_eq!(
            code(records.record_export(outside, &export)),
            Some("records/outside-folder"),
            "{outside}"
        );
    }
    assert_eq!(
        code(readings.records()?.move_folder("memory/readings/shelf", "memory/shelf")),
        Some("records/outside-folder")
    );
    assert_eq!(stored(&readings)?, before);
    Ok(())
}

#[test]
fn a_path_outside_the_folder_finds_nothing_and_a_lookup_in_another_case_still_finds() -> TestResult {
    let mut readings = filled(&PATHS)?;
    let mut records = readings.records()?;

    assert_eq!(records.get("MEMORY/Readings/ONE.md")?.record.path, PATHS[1]);
    for outside in ["memory/elsewhere/one.md", "one.md"] {
        assert_eq!(code(records.get(outside)), Some("records/not-found"), "{outside}");
        assert_eq!(
            code(records.delete(outside, &hash_of("R-001 next"))),
            Some("records/not-found")
        );
        assert_eq!(code(records.move_record(outside, PATHS[1])), Some("records/not-found"));
        assert_eq!(records.export(outside)?, None, "{outside}");
        records.forget_export(outside)?;
    }
    assert_eq!(told(&mut readings)?.1.len(), 4);
    Ok(())
}

#[test]
fn a_folder_that_holds_every_record_is_taken_and_no_vault_path_changes() -> TestResult {
    // Each folder, with how the tables then hold the first and last record.
    for (folder, first, last) in [
        ("memory", "readings/memory/readings/one.md", "readings/shelf/two.md"),
        (
            "",
            "memory/readings/memory/readings/one.md",
            "memory/readings/shelf/two.md",
        ),
    ] {
        let mut readings = filled(&PATHS)?;
        let before = told(&mut readings)?;

        move_to(&mut readings, folder, true)?;

        assert_eq!(folder_of(&readings)?, (folder.to_owned(), true), "{folder}");
        assert_eq!(told(&mut readings)?, before, "{folder}");
        let (records, exports) = stored(&readings)?;
        assert_eq!(
            (records.first().map(String::as_str), records.last().map(String::as_str)),
            (Some(first), Some(last))
        );
        assert_eq!(records, exports, "{folder}");

        // And back again, narrower.
        move_to(&mut readings, FOLDER, true)?;
        assert_eq!(folder_of(&readings)?, (FOLDER.to_owned(), true));
        assert_eq!(told(&mut readings)?, before);
        assert_eq!(stored(&readings)?.0.last().map(String::as_str), Some("shelf/two.md"));
    }
    Ok(())
}

#[test]
fn a_folder_that_does_not_hold_every_record_rewrites_nothing() -> TestResult {
    let paths = ["memory/readings/shelf/one.md", "memory/readings/two.md"];
    for (folder, includes_subfolders) in [
        ("memory/readings/shelf", true),
        ("memory/reading", true),
        ("memory/readings-old", true),
        ("memory/Readings", true),
        ("memory", false),
        (FOLDER, false),
    ] {
        let mut readings = filled(&paths)?;
        let before = (stored(&readings)?, told(&mut readings)?);

        move_to(&mut readings, folder, includes_subfolders)?;

        assert_eq!(folder_of(&readings)?, (FOLDER.to_owned(), true), "{folder}");
        assert_eq!((stored(&readings)?, told(&mut readings)?), before, "{folder}");
    }
    Ok(())
}

#[test]
fn a_change_of_subfolders_alone_is_taken_when_every_record_is_direct() -> TestResult {
    let mut readings = filled(&["memory/readings/one.md"])?;
    let before = stored(&readings)?;

    move_to(&mut readings, FOLDER, false)?;

    assert_eq!(folder_of(&readings)?, (FOLDER.to_owned(), false));
    assert_eq!(stored(&readings)?, before);
    Ok(())
}

#[test]
fn an_empty_base_takes_any_folder() -> TestResult {
    for folder in ["memory/reading", "memory/Readings", "elsewhere", "", "memory"] {
        let mut readings = Readings::new()?;

        move_to(&mut readings, folder, false)?;

        assert_eq!(folder_of(&readings)?, (folder.to_owned(), false), "{folder}");
    }
    Ok(())
}

#[test]
fn a_note_without_a_record_that_the_new_folder_cannot_name_is_forgotten() -> TestResult {
    let mut readings = filled(&["memory/readings/shelf/one.md", "memory/readings/two.md"])?;
    readings
        .records()?
        .delete("memory/readings/two.md", &hash_of("R-001 next"))?;

    move_to(&mut readings, "memory/readings/shelf", true)?;

    assert_eq!(
        stored(&readings)?,
        (vec!["one.md".to_owned()], vec!["one.md".to_owned()])
    );
    Ok(())
}

#[test]
fn a_rewrite_that_fails_part_way_leaves_everything_as_it_was() -> TestResult {
    let mut readings = filled(&PATHS)?;
    // The records are rewritten by then, and the rows of the generated notes are not.
    readings
        .database
        .connection
        .execute_batch("CREATE TRIGGER stop BEFORE UPDATE ON exports BEGIN SELECT RAISE(ABORT, 'stopped'); END")?;
    let before = (stored(&readings)?, told(&mut readings)?, folder_of(&readings)?);

    let moved = move_to(&mut readings, "memory", true);

    assert_eq!(code(moved), Some("records/storage"));
    assert_eq!(
        (stored(&readings)?, told(&mut readings)?, folder_of(&readings)?),
        before
    );
    Ok(())
}

#[test]
fn a_folder_is_read_from_above_at_and_below_the_bases_own() -> TestResult {
    let mut readings = filled(&PATHS)?;
    let under = |readings: &mut Readings, folder: &str, subfolders: bool| {
        let records = readings.records()?;
        let found = records.records_under(folder, subfolders)?;
        let paths: Vec<String> = found.into_iter().map(|stored| stored.record.path).collect();
        Ok::<_, RecordsError>((
            paths,
            records.paths_deeper(folder)?,
            records.paths_around(folder)?.len(),
        ))
    };
    let all = PATHS.map(String::from).to_vec();
    let deeper = vec![PATHS[0].to_owned(), PATHS[2].to_owned(), PATHS[3].to_owned()];

    for above in ["", "memory"] {
        assert_eq!(
            under(&mut readings, above, true)?,
            (all.clone(), all.clone(), 4),
            "{above}"
        );
        assert_eq!(
            under(&mut readings, above, false)?,
            (Vec::new(), all.clone(), 4),
            "{above}"
        );
    }
    assert_eq!(under(&mut readings, FOLDER, true)?, (all.clone(), deeper.clone(), 4));
    assert_eq!(
        under(&mut readings, FOLDER, false)?,
        (vec![PATHS[1].to_owned()], deeper, 4)
    );
    let shelf = vec![PATHS[3].to_owned()];
    assert_eq!(
        under(&mut readings, "memory/readings/shelf", false)?,
        (shelf, Vec::new(), 1)
    );
    for apart in ["memory/reading", "memory/Readings", "memory/readings-old", "elsewhere"] {
        assert_eq!(
            under(&mut readings, apart, true)?,
            (Vec::new(), Vec::new(), 0),
            "{apart}"
        );
    }
    assert_eq!(readings.records()?.paths_below("memory")?, all);
    assert_eq!(readings.records()?.paths_below("memory/Readings")?, [] as [String; 0]);
    Ok(())
}

#[test]
fn records_opened_before_another_connection_takes_a_wider_folder_still_join_the_right_paths() -> TestResult {
    let mut readings = filled(&PATHS)?;
    let mut elsewhere = readings.again()?;
    let (id, columns) = (readings.id.clone(), readings.columns.clone());
    let records = elsewhere.records_of(&id, &columns)?;

    move_to(&mut readings, "memory", true)?;

    assert_eq!(records.get(PATHS[1])?.record.path, PATHS[1]);
    assert_eq!(records.records_under(FOLDER, true)?.len(), PATHS.len());
    Ok(())
}

#[test]
fn a_folder_below_the_bases_own_is_searched_for_rather_than_scanned() -> TestResult {
    let mut readings = Readings::new()?;
    let records = readings.records()?;
    let sql = records.selecting(
        "WHERE _path >= ?1 AND _path < ?2 AND substr(_path, 1, length(?1)) = ?1 COLLATE BINARY \
         ORDER BY _path COLLATE BINARY",
    );

    let plan: String =
        records
            .connection
            .query_row(&format!("EXPLAIN QUERY PLAN {sql}"), ["shelf/", "shelf0"], |row| {
                row.get(3)
            })?;

    assert!(plan.starts_with("SEARCH"), "{plan}");
    Ok(())
}

fn note<'a>(record: &'a crate::Record, source: &'a contextos_core::ContentHash) -> NoteCopy<'a> {
    NoteCopy {
        record,
        source,
        created: T0,
        modified: T0,
        copied: T0,
    }
}

#[test]
fn a_copy_filled_from_notes_in_another_folder_takes_that_folder_with_them_or_not_at_all() -> TestResult {
    let mut readings = Readings::new()?;
    let id = register(&mut readings.database, "copy.base", &readings.columns, BaseRole::Copy)?;
    let source = hash_of("note");
    let (old, new) = (reading_at("copy/one.md", "R-001"), reading_at("shelf/two.md", "R-002"));
    let held = [note(&old, &source)];
    readings
        .database
        .records_of(&id, &readings.columns)?
        .apply_copies(CopyChanges {
            notes: &held,
            ..CopyChanges::default()
        })?;
    let shelf = BaseLocation {
        path: "copy.base".to_owned(),
        folder: "shelf".to_owned(),
        includes_subfolders: true,
    };
    let stale = [old.path.clone()];
    let notes = [note(&new, &source)];
    let changes = CopyChanges {
        stale: &stale,
        notes: &notes,
        folder: Some(&shelf),
        ..CopyChanges::default()
    };

    let mut records = readings.database.records_of(&id, &readings.columns)?;
    let refused = records.promote(changes, |_| Err(RecordsError::NotLost));
    assert!(refused.is_err());
    assert_eq!(
        records
            .entries()?
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        [&old.path]
    );
    records.apply_copies(changes)?;

    assert_eq!(records.get(&new.path)?.record, new);
    let base = readings.database.base_with_id(&id)?.ok_or("not registered")?;
    assert_eq!(base.base.location.folder, "shelf");
    Ok(())
}
