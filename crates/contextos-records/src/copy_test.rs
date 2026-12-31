use serde_json::json;
use time::macros::datetime;

use super::*;
use crate::test_support::{READINGS, TestResult, base_id, code, columns, hash_of, location, object, open, register};
use crate::{BaseId, NewBase, RecordColumns, VaultDatabase};

/// A vault database holding a copy base of readings.
struct Copied {
    directory: tempfile::TempDir,
    database: VaultDatabase,
    id: BaseId,
    columns: RecordColumns,
}

impl Copied {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let mut database = VaultDatabase::open_or_create(directory.path())?;
        let columns = columns(&json!({"state": {"type": "text"}}))?;
        let id = register(&mut database, READINGS, &columns, BaseRole::Copy)?;
        Ok(Self {
            directory,
            database,
            id,
            columns,
        })
    }

    fn records(&mut self) -> Result<BaseRecords<'_>, RecordsError> {
        self.database.records_of(&self.id, &self.columns)
    }

    fn role(&self) -> Result<Option<BaseRole>, RecordsError> {
        Ok(self.database.base_with_id(&self.id)?.map(|summary| summary.base.role))
    }
}

fn count(records: &mut BaseRecords<'_>, number: u64) -> Result<(), RecordsError> {
    records.apply_copies(CopyChanges {
        counts: &[("BOOK".to_owned(), number)],
        ..CopyChanges::default()
    })
}

fn record(path: &str, id: &str) -> Record {
    Record {
        path: path.to_owned(),
        frontmatter: object(json!({"id": id})),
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
fn a_copy_is_promoted_once_and_says_so_to_anyone_who_asks() -> TestResult {
    let mut copied = Copied::new()?;
    assert_eq!(copied.records()?.role()?, BaseRole::Copy);

    copied
        .records()?
        .promote(CopyChanges::default(), |_| Ok::<_, RecordsError>(()))?;

    let mut elsewhere = open(copied.directory.path())?;
    let role = elsewhere.records_of(&copied.id, &copied.columns)?.role()?;
    assert_eq!(role, BaseRole::Primary);
    Ok(())
}

#[test]
fn only_a_copy_is_emptied_or_written_from_notes() -> TestResult {
    let mut copied = Copied::new()?;
    count(&mut copied.records()?, 4)?;
    let source = hash_of("note");
    let one = record("memory/readings/one.md", "BOOK-1");
    copied.records()?.apply_copies(CopyChanges {
        notes: &[note(&one, &source)],
        ..CopyChanges::default()
    })?;
    let revision = copied.records()?.get(&one.path)?.revision;

    let wider = columns(&json!({"state": {"type": "integer"}}))?;
    copied.database.reset_copy(&copied.id, &wider)?;
    copied.columns = wider;

    assert_eq!(copied.records()?.last_key("BOOK")?, 0);
    assert_eq!(copied.records()?.copies()?.len(), 0);
    copied.records()?.apply_copies(CopyChanges {
        notes: &[note(&one, &source)],
        ..CopyChanges::default()
    })?;
    assert!(
        copied.records()?.get(&one.path)?.revision > revision,
        "a revision was used again"
    );
    count(&mut copied.records()?, 9)?;
    count(&mut copied.records()?, 2)?;
    copied
        .records()?
        .promote(CopyChanges::default(), |_| Ok::<_, RecordsError>(()))?;

    let columns = copied.columns.clone();
    let reset = copied.database.reset_copy(&copied.id, &columns);
    assert_eq!(code(reset), Some("records/primary-changed"));
    assert_eq!(code(count(&mut copied.records()?, 90)), Some("records/primary-changed"));
    assert_eq!(copied.records()?.last_key("BOOK")?, 9);
    assert_eq!(copied.records()?.entries()?.len(), 1);
    assert_eq!(copied.role()?, Some(BaseRole::Primary));
    Ok(())
}

#[test]
fn a_copy_whose_last_note_is_refused_leaves_everything_as_it_was() -> TestResult {
    let mut copied = Copied::new()?;
    let source = hash_of("note");
    let one = record("memory/readings/one.md", "BOOK-1");
    let two = record("memory/readings/two.md", "BOOK-2");
    let mut records = copied.records()?;
    records.apply_copies(CopyChanges {
        stale: &[],
        notes: &[note(&one, &source), note(&two, &source)],
        counts: &[("BOOK".to_owned(), 4)],
        folder: None,
    })?;
    let held = (records.copies()?, records.entries()?, records.last_key("BOOK")?);
    assert_eq!(held.2, 4);
    let three = record("memory/readings/three.md", "BOOK-30");
    let taken = record("memory/readings/four.md", "book-2");

    let refused = records.apply_copies(CopyChanges {
        stale: std::slice::from_ref(&one.path),
        notes: &[note(&three, &source), note(&taken, &source)],
        counts: &[("BOOK".to_owned(), 90)],
        folder: None,
    });

    assert_eq!(refused.err().map(|error| error.code()), Some("records/duplicate-id"));
    assert_eq!((records.copies()?, records.entries()?, records.last_key("BOOK")?), held);
    Ok(())
}

#[test]
fn a_promotion_that_verification_refuses_changes_nothing() -> TestResult {
    let mut copied = Copied::new()?;
    let source = hash_of("note");
    let one = record("memory/readings/one.md", "BOOK-1");

    let refused = copied.records()?.promote(
        CopyChanges {
            notes: &[note(&one, &source)],
            ..CopyChanges::default()
        },
        |records| {
            // What is verified is what the base would hold.
            assert_eq!(records.copies()?.len(), 1);
            Err(RecordsError::NotLost)
        },
    );

    assert!(matches!(refused, Err(RecordsError::NotLost)));
    assert_eq!(copied.role()?, Some(BaseRole::Copy));
    assert_eq!(copied.records()?.entries()?, []);
    Ok(())
}

#[test]
fn a_base_is_added_whole_with_its_records_or_not_at_all() -> TestResult {
    let mut copied = Copied::new()?;
    let source = hash_of("note");
    let one = record("memory/books/one.md", "BOOK-1");
    let id = base_id("memory/books.base");
    let place = location("memory/books.base");
    let columns = copied.columns.clone();
    let new = NewBase {
        id: &id,
        location: &place,
        role: BaseRole::Primary,
        columns: &columns,
    };
    let notes = [note(&one, &source)];
    let changes = CopyChanges {
        notes: &notes,
        ..CopyChanges::default()
    };

    let refused = copied.database.add_base(new, changes, |_| Err(RecordsError::NotLost));
    assert!(refused.is_err());
    assert_eq!(copied.database.base_with_id(&id)?, None);

    copied.database.add_base(new, changes, |_| Ok::<_, RecordsError>(()))?;

    let added = copied.database.base_with_id(&id)?.ok_or("not added")?;
    assert_eq!(
        (added.base.role, added.holds_records, added.counted_keys),
        (BaseRole::Primary, true, true)
    );
    let records = copied.database.records_of(&id, &columns)?;
    assert_eq!(records.get(&one.path)?.record, one);
    Ok(())
}
