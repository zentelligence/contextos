use std::error::Error;
use std::path::Path;

use serde_json::json;
use sha2::{Digest, Sha256};
use time::macros::datetime;

use super::*;
use crate::NewDatabase;

type TestResult = Result<(), Box<dyn Error>>;

/// A fixture is always a JSON object literal; anything else yields an empty map, which the calling test's own
/// assertions then fail on.
fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn database(state: &Path, base: &str, columns: &Value) -> Result<RecordDatabase, RecordsError> {
    Ok(RecordDatabase {
        state_directory: state.to_path_buf(),
        id: DatabaseId::from(NewDatabase { base, at: T0 }),
        owner: Owner {
            base: base.to_owned(),
            folder: "memory/readings".to_owned(),
            includes_subfolders: true,
        },
        columns: RecordColumns::try_from(&object(json!({"columns": columns})))?,
        role: DatabaseRole::Primary,
    })
}

fn readings(state: &Path) -> Result<RecordDatabase, RecordsError> {
    database(
        state,
        "memory/readings.base",
        &json!({
            "state": {"type": "text", "required": true},
            "count": {"type": "integer"},
            "ratio": {"type": "number"},
            "open": {"type": "boolean"},
            "due": {"type": "date"},
            "depends-on": {"type": "list"},
        }),
    )
}

const T0: OffsetDateTime = datetime!(2026-12-29 10:00 +11);
const T1: OffsetDateTime = datetime!(2026-12-29 10:05 +11);

fn path_of(id: &str) -> String {
    format!("memory/readings/2026/{}.md", id.to_lowercase())
}

/// A distinct, well-formed hash per piece of text, standing in for the hash of the record as a reader sees it.
fn hash_of(text: &str) -> ContentHash {
    ContentHash::from(<[u8; 32]>::from(Sha256::digest(text.as_bytes())))
}

fn reading(id: &str, state: &str) -> Record {
    Record {
        path: path_of(id),
        frontmatter: object(json!({"id": id, "title": format!("Reading {id}"), "state": state})),
        body: format!("Body of {id}\n"),
        content_hash: hash_of(&format!("{id} {state}")),
        size: 64,
    }
}

fn code<T>(result: Result<T, RecordsError>) -> Option<&'static str> {
    result.err().map(|error| error.code())
}

#[test]
fn a_record_comes_back_from_a_reopened_database_with_every_value_and_type_it_was_given() -> TestResult {
    let state = tempfile::tempdir()?;
    let record = Record {
        frontmatter: object(json!({
            "id": "R-001", "type": "reading", "title": "It's \"quoted\"; -- ☃", "status": "new", "tags": ["a", "b"],
            "aliases": [], "summary": "", "state": "next", "count": i64::MIN, "ratio": 2, "open": false,
            "due": "2026-12-29", "depends-on": ["[[r-002]]"],
        })),
        body: "# Heading\n\nText with \0 and ☃\n".to_owned(),
        ..reading("R-001", "next")
    };
    SqliteRecords::create(readings(state.path())?)?.insert(&record, T0)?;

    let stored = SqliteRecords::open(readings(state.path())?)?.get(&path_of("R-001"))?;

    assert_eq!(stored.record, record);
    assert_eq!((stored.created, stored.modified), (T0, T0));
    Ok(())
}

#[test]
fn whole_and_fractional_numbers_keep_their_kind() -> TestResult {
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(readings(state.path())?)?;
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
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(readings(state.path())?)?;
    let mut with_null = reading("R-001", "next");
    with_null.frontmatter.insert("due".to_owned(), Value::Null);

    records.insert(&with_null, T0)?;

    assert_eq!(records.get(&path_of("R-001"))?.record, reading("R-001", "next"));
    Ok(())
}

#[test]
fn a_missing_database_is_reported_and_never_created_empty() -> TestResult {
    let state = tempfile::tempdir()?;
    assert_eq!(
        code(SqliteRecords::open(readings(state.path())?)),
        Some("records/database-missing")
    );
    assert_eq!(std::fs::read_dir(state.path())?.count(), 0);
    Ok(())
}

#[test]
fn creating_over_an_existing_database_is_refused_and_keeps_its_records() -> TestResult {
    let state = tempfile::tempdir()?;
    SqliteRecords::create(readings(state.path())?)?.insert(&reading("R-001", "next"), T0)?;

    assert_eq!(
        code(SqliteRecords::create(readings(state.path())?)),
        Some("records/database-exists")
    );
    assert_eq!(SqliteRecords::open(readings(state.path())?)?.entries()?.len(), 1);
    Ok(())
}

#[test]
fn two_bases_keep_separate_records() -> TestResult {
    let state = tempfile::tempdir()?;
    let columns = json!({"state": {"type": "text"}});
    SqliteRecords::create(database(state.path(), "a.base", &columns)?)?.insert(&reading("R-001", "a"), T0)?;
    let other = SqliteRecords::create(database(state.path(), "b.base", &columns)?)?;

    assert_eq!(code(other.get(&path_of("R-001"))), Some("records/not-found"));
    Ok(())
}

#[test]
fn records_are_listed_by_path_without_reading_their_bodies() -> TestResult {
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(readings(state.path())?)?;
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
fn an_id_and_a_path_are_each_taken_once_whatever_their_case() -> TestResult {
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(readings(state.path())?)?;
    records.insert(&reading("R-001", "next"), T0)?;

    assert_eq!(
        code(records.insert(
            &Record {
                path: "elsewhere.md".to_owned(),
                ..reading("r-001", "done")
            },
            T0
        )),
        Some("records/duplicate-id")
    );
    let same_path = Record {
        path: path_of("R-001").to_uppercase(),
        ..reading("R-002", "next")
    };
    assert_eq!(code(records.insert(&same_path, T0)), Some("records/duplicate-path"));
    assert_eq!(records.entries()?.len(), 1);
    Ok(())
}

#[test]
fn a_record_that_does_not_fit_its_columns_is_refused_and_not_stored() -> TestResult {
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(readings(state.path())?)?;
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
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(readings(state.path())?)?;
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
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(readings(state.path())?)?;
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
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(readings(state.path())?)?;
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
fn a_delete_needs_the_version_the_caller_read_and_leaves_other_records() -> TestResult {
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(readings(state.path())?)?;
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
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(readings(state.path())?)?;
    let record = reading("R-001", "next");
    records.insert(&record, T0)?;
    records.insert(&reading("R-002", "next"), T0)?;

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
    assert_eq!(moved.modified, T0);
    Ok(())
}

#[test]
fn moving_a_folder_moves_every_record_below_it_and_nothing_beside_it_or_nothing_at_all() -> TestResult {
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(readings(state.path())?)?;
    for (id, path) in [
        ("R-001", "a/x_1/r-001.md"),
        ("R-002", "a/x_1/deep/r-002.md"),
        ("R-003", "a/xy1/r-003.md"),
        ("R-004", "a/x_10/r-004.md"),
        ("R-005", "b/deep/r-002.md"),
    ] {
        records.insert(
            &Record {
                path: path.to_owned(),
                ..reading(id, "next")
            },
            T0,
        )?;
    }
    let paths = |records: &SqliteRecords| -> Result<Vec<String>, RecordsError> {
        Ok(records.entries()?.into_iter().map(|entry| entry.path).collect())
    };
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
    let state = tempfile::tempdir()?;
    SqliteRecords::create(database(state.path(), "a.base", &json!({"state": {"type": "text"}}))?)?
        .insert(&reading("R-001", "next"), T0)?;
    let wider = json!({"owner": {"type": "text"}, "state": {"type": "text"}});

    let mut records = SqliteRecords::open(database(state.path(), "a.base", &wider)?)?;
    let before = records.get(&path_of("R-001"))?;
    assert_eq!(before.record, reading("R-001", "next"));
    let mut owned = reading("R-001", "next");
    owned.frontmatter.insert("owner".to_owned(), json!("sam"));
    records.update(&owned, &before.record.content_hash, T1)?;
    assert_eq!(records.get(&path_of("R-001"))?.record, owned);
    Ok(())
}

#[test]
fn a_column_removed_or_retyped_is_refused_and_its_values_are_kept() -> TestResult {
    let state = tempfile::tempdir()?;
    let original = json!({"state": {"type": "text"}, "due": {"type": "text"}});
    SqliteRecords::create(database(state.path(), "a.base", &original)?)?.insert(&reading("R-001", "next"), T0)?;

    for changed in [
        json!({"due": {"type": "text"}}),
        json!({"state": {"type": "integer"}, "due": {"type": "text"}}),
        json!({"state": {"type": "text"}, "due": {"type": "date"}}),
    ] {
        let opened = SqliteRecords::open(database(state.path(), "a.base", &changed)?);
        assert_eq!(code(opened), Some("records/column-changed"), "{changed}");
    }
    let kept = SqliteRecords::open(database(state.path(), "a.base", &original)?)?.get(&path_of("R-001"))?;
    assert_eq!(kept.record, reading("R-001", "next"));
    Ok(())
}

#[test]
fn a_file_that_is_not_a_database_is_reported_and_left_as_it_is() -> TestResult {
    let state = tempfile::tempdir()?;
    drop(SqliteRecords::create(readings(state.path())?)?);
    let folder = state.path().join("records");
    let file = std::fs::read_dir(&folder)?.next().ok_or("no database")??.path();
    let garbage = "not a database ".repeat(400);
    std::fs::write(&file, &garbage)?;

    assert_eq!(
        code(SqliteRecords::open(readings(state.path())?)),
        Some("records/database-damaged")
    );
    assert_eq!(std::fs::read_to_string(&file)?, garbage);
    Ok(())
}

#[test]
fn named_paths_are_removed_together() -> TestResult {
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(readings(state.path())?)?;
    records.insert(&reading("R-001", "next"), T0)?;
    records.insert(&reading("R-002", "next"), T0)?;

    records.delete_paths(&[path_of("R-001"), path_of("R-002")])?;

    assert_eq!(records.entries()?.len(), 0);
    Ok(())
}

#[test]
fn a_counter_rises_with_every_stored_key_and_never_falls() -> TestResult {
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(readings(state.path())?)?;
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
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(readings(state.path())?)?;
    records.insert(&reading("R-001", "next"), T0)?;
    let taken = Record {
        path: path_of("elsewhere"),
        ..reading("R-001", "done")
    };
    let mut undeclared = reading("R-008", "next");
    undeclared.frontmatter.insert("colour".to_owned(), json!("red"));

    assert_eq!(code(records.insert(&taken, T1)), Some("records/duplicate-id"));
    assert_eq!(code(records.insert(&undeclared, T1)), Some("io/record-field"));
    assert_eq!(records.last_key("R")?, 1);
    Ok(())
}

#[test]
fn every_commit_is_flushed_through_to_the_drive() -> TestResult {
    let state = tempfile::tempdir()?;
    let created = SqliteRecords::create(readings(state.path())?)?;
    let opened = SqliteRecords::open(readings(state.path())?)?;
    for records in [created, opened] {
        let pragma = |name: &str| {
            records
                .connection
                .pragma_query_value(None, name, |row| row.get::<_, i64>(0))
        };
        assert_eq!(pragma("fullfsync")?, 1);
        assert_eq!(pragma("synchronous")?, 3);
    }
    Ok(())
}

/// Places files as the host does, noting each step, and fails at the folder `refuses` if it is asked to settle it.
#[derive(Default)]
struct Watched {
    steps: std::cell::RefCell<Vec<(&'static str, PathBuf)>>,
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
    let state = tempfile::tempdir()?;
    let records = state.path().join("records");
    let columns = json!({"state": {"type": "text"}});
    let first = Watched::default();
    let second = Watched::default();

    SqliteRecords::build_with(database(state.path(), "a.base", &columns)?, &first)?;
    SqliteRecords::build_with(database(state.path(), "b.base", &columns)?, &second)?;

    let named = |base: &str| database(state.path(), base, &columns).map(|database| database.file());
    // The records folder was new the first time, so its own name had to reach the disk too.
    assert_eq!(
        first.steps.take(),
        [
            ("rename", named("a.base")?),
            ("settle", records.clone()),
            ("settle", state.path().to_path_buf())
        ]
    );
    assert_eq!(second.steps.take(), [("rename", named("b.base")?), ("settle", records)]);
    Ok(())
}

#[test]
fn a_new_database_whose_folder_cannot_be_flushed_is_not_reported_as_made() -> TestResult {
    let state = tempfile::tempdir()?;
    let files = Watched {
        refuses: Some(state.path().join("records")),
        ..Watched::default()
    };

    let built = SqliteRecords::build_with(readings(state.path())?, &files);

    assert_eq!(code(built), Some("records/storage"));
    Ok(())
}

/// The names of the columns the database's table has.
fn table_columns(state: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let connection = Connection::open(readings(state)?.file())?;
    let names = connection
        .prepare("SELECT name FROM pragma_table_info('records')")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(names)
}

#[test]
fn reading_a_database_never_adds_a_column_so_a_misspelt_one_can_be_put_right() -> TestResult {
    let state = tempfile::tempdir()?;
    let base = "memory/readings.base";
    SqliteRecords::create(database(state.path(), base, &json!({"state": {"type": "text"}}))?)?
        .insert(&reading("R-001", "next"), T0)?;
    let before = table_columns(state.path())?;
    let misspelt = json!({"state": {"type": "text"}, "onwer": {"type": "text"}});

    let records = SqliteRecords::open(database(state.path(), base, &misspelt)?)?;
    assert_eq!(records.get(&path_of("R-001"))?.record, reading("R-001", "next"));
    assert_eq!(records.entries()?.len(), 1);
    drop(records);

    assert_eq!(table_columns(state.path())?, before);
    let righted = json!({"state": {"type": "text"}, "owner": {"type": "text"}});
    SqliteRecords::open(database(state.path(), base, &righted)?)?;
    Ok(())
}

#[test]
fn only_the_records_at_below_and_above_a_path_are_found() -> TestResult {
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(readings(state.path())?)?;
    // `%` and `_` stand for other characters in a pattern, and only for themselves in a path.
    for (id, path) in [
        ("R-001", "memory/readings/a_%/one.md"),
        ("R-002", "memory/readings/ab/two.md"),
        ("R-003", "memory/readings/a_%.md"),
        ("R-004", "memory/readings/A_%/upper.md"),
    ] {
        let record = Record {
            path: path.to_owned(),
            ..reading(id, "next")
        };
        records.insert(&record, T0)?;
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
fn a_write_adds_the_columns_it_needs_with_the_record_or_not_at_all() -> TestResult {
    let state = tempfile::tempdir()?;
    let base = "memory/readings.base";
    let narrow = json!({"state": {"type": "text"}});
    let wide = json!({"state": {"type": "text"}, "owner": {"type": "text"}});
    let first = reading("R-001", "next");
    SqliteRecords::create(database(state.path(), base, &narrow)?)?.insert(&first, T0)?;
    let before = table_columns(state.path())?;
    let mut records = SqliteRecords::open(database(state.path(), base, &wide)?)?;
    // Opened before the column was there, and reading after another writer has added it.
    let reader = SqliteRecords::open(database(state.path(), base, &wide)?)?;
    let mut taken = reading("R-001", "done");
    taken.path = path_of("R-002");

    assert_eq!(code(records.insert(&taken, T1)), Some("records/duplicate-id"));
    let outdated = records.update(&first, &hash_of("another version"), T1);
    assert_eq!(code(outdated), Some("io/conflict"));
    assert_eq!(table_columns(state.path())?, before);

    let mut owned = reading("R-002", "next");
    owned.frontmatter.insert("owner".to_owned(), json!("sam"));
    records.insert(&owned, T1)?;
    assert_eq!(records.get(&owned.path)?.record, owned);
    assert_eq!(reader.get(&owned.path)?.record, owned);
    assert_eq!(records.get(&first.path)?.record, first);
    Ok(())
}

#[test]
fn a_column_another_writer_added_and_this_template_lacks_refuses_the_write() -> TestResult {
    let state = tempfile::tempdir()?;
    let base = "memory/readings.base";
    let narrow = json!({"state": {"type": "text"}});
    let wide = json!({"state": {"type": "text"}, "owner": {"type": "text"}});
    let mut behind = SqliteRecords::create(database(state.path(), base, &narrow)?)?;
    SqliteRecords::open(database(state.path(), base, &wide)?)?.insert(&reading("R-001", "next"), T0)?;

    let refused = behind.insert(&reading("R-002", "next"), T1);

    assert_eq!(code(refused), Some("records/column-changed"));
    Ok(())
}

#[test]
fn the_records_around_a_path_are_searched_for_rather_than_scanned() -> TestResult {
    let state = tempfile::tempdir()?;
    let records = SqliteRecords::create(readings(state.path())?)?;
    for (query, values) in [(AT_PATH, vec!["a"]), (BELOW_FOLDER, vec!["a/", "a0"])] {
        let plan: String = records.connection.query_row(
            &format!("EXPLAIN QUERY PLAN {query}"),
            params_from_iter(values),
            |row| row.get(3),
        )?;
        assert!(plan.starts_with("SEARCH"), "{plan}");
    }
    Ok(())
}
