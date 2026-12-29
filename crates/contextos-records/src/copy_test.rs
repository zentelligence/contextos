use std::error::Error;
use std::path::Path;

use serde_json::json;
use time::macros::datetime;

use super::*;
use crate::{DatabaseId, NewDatabase, Owner, database_summary};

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
    records.raise_key("BOOK", 4)?;
    drop(records);

    let mut rebuilt = SqliteRecords::replace(database(state.path(), DatabaseRole::Secondary)?)?;
    assert_eq!(rebuilt.last_key("BOOK")?, 0);
    rebuilt.raise_key("BOOK", 9)?;
    rebuilt.raise_key("BOOK", 2)?;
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
