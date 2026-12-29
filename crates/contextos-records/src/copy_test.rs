use std::error::Error;
use std::path::Path;

use contextos_core::ContentHash;
use serde_json::json;
use sha2::{Digest, Sha256};
use time::macros::datetime;

use super::*;
use crate::{DatabaseId, NewDatabase, Owner, Record, database_summary};

type TestResult = Result<(), Box<dyn Error>>;

fn database(state: &Path, role: DatabaseRole) -> Result<RecordDatabase, Box<dyn Error>> {
    let template = json!({"columns": {"state": {"type": "text"}}});
    let base = "memory/readings.base";
    Ok(RecordDatabase {
        state_directory: state.to_path_buf(),
        id: DatabaseId::from(NewDatabase {
            base,
            at: datetime!(2026-12-29 10:00 +11),
        }),
        owner: Owner {
            base: base.to_owned(),
            folder: "memory/readings".to_owned(),
            includes_subfolders: true,
        },
        columns: crate::RecordColumns::try_from(template.as_object().ok_or("not a map")?)?,
        role,
    })
}

fn count(records: &mut SqliteRecords, number: u64) -> Result<(), RecordsError> {
    records.apply_copies(CopyChanges {
        stale: &[],
        notes: &[],
        counts: &[("BOOK".to_owned(), number)],
    })
}

#[test]
fn a_secondary_is_promoted_once_and_says_so_to_anyone_who_asks() -> TestResult {
    let state = tempfile::tempdir()?;
    let new = database(state.path(), DatabaseRole::Secondary)?;
    let mut records = SqliteRecords::create(new.clone())?;
    assert_eq!(records.role()?, DatabaseRole::Secondary);

    records.promote()?;

    let summary = database_summary(state.path(), &new.id)?.ok_or("no database")?;
    assert_eq!(summary.role, DatabaseRole::Primary);
    Ok(())
}

#[test]
fn only_a_secondary_is_replaced() -> TestResult {
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(database(state.path(), DatabaseRole::Secondary)?)?;
    count(&mut records, 4)?;
    drop(records);

    let mut rebuilt = SqliteRecords::replace(database(state.path(), DatabaseRole::Secondary)?)?;
    assert_eq!(rebuilt.last_key("BOOK")?, 0);
    count(&mut rebuilt, 9)?;
    count(&mut rebuilt, 2)?;
    rebuilt.promote()?;
    drop(rebuilt);

    let refused = SqliteRecords::replace(database(state.path(), DatabaseRole::Secondary)?);

    assert_eq!(
        refused.err().map(|error| error.code()),
        Some("records/database-primary")
    );
    let kept = SqliteRecords::open(database(state.path(), DatabaseRole::Secondary)?)?;
    assert_eq!(kept.last_key("BOOK")?, 9);
    assert_eq!(kept.role()?, DatabaseRole::Primary);
    Ok(())
}

fn hash_of(text: &str) -> ContentHash {
    ContentHash::from(<[u8; 32]>::from(Sha256::digest(text.as_bytes())))
}

fn record(path: &str, id: &str) -> Record {
    let frontmatter = [("id".to_owned(), json!(id))].into_iter().collect();
    Record {
        path: path.to_owned(),
        frontmatter,
        body: String::new(),
        content_hash: hash_of(id),
        size: 1,
    }
}

fn note<'a>(record: &'a Record, source: &'a ContentHash) -> NoteCopy<'a> {
    let at = datetime!(2026-12-29 10:00 +11);
    NoteCopy {
        record,
        source,
        created: at,
        modified: at,
        copied: at,
    }
}

#[test]
fn a_copy_whose_last_note_is_refused_leaves_everything_as_it_was() -> TestResult {
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(database(state.path(), DatabaseRole::Secondary)?)?;
    let source = hash_of("note");
    let one = record("memory/readings/one.md", "BOOK-1");
    let two = record("memory/readings/two.md", "BOOK-2");
    records.apply_copies(CopyChanges {
        stale: &[],
        notes: &[note(&one, &source), note(&two, &source)],
        counts: &[("BOOK".to_owned(), 4)],
    })?;
    let held = (records.copies()?, records.entries()?, records.last_key("BOOK")?);
    assert_eq!(held.2, 4);
    let three = record("memory/readings/three.md", "BOOK-30");
    let taken = record("memory/readings/four.md", "book-2");

    let refused = records.apply_copies(CopyChanges {
        stale: std::slice::from_ref(&one.path),
        notes: &[note(&three, &source), note(&taken, &source)],
        counts: &[("BOOK".to_owned(), 90)],
    });

    assert_eq!(refused.err().map(|error| error.code()), Some("records/duplicate-id"));
    assert_eq!((records.copies()?, records.entries()?, records.last_key("BOOK")?), held);
    Ok(())
}
