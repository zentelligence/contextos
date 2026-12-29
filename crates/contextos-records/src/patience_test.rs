use super::*;

use std::cell::Cell;
use std::error::Error;

use rusqlite::Connection;
use serde_json::json;
use time::macros::datetime;

use crate::{
    DatabaseCondition, DatabaseId, DatabaseRole, NewDatabase, Owner, RecordColumns, RecordDatabase, RecordEntry,
    RecordsError, SqliteRecords, database_summary, inspect_database,
};

fn database(state: &Path) -> Result<RecordDatabase, Box<dyn Error>> {
    let template = json!({"columns": {"state": {"type": "text"}}});
    let base = "memory/readings.base";
    Ok(RecordDatabase {
        state_directory: state.to_path_buf(),
        id: DatabaseId::from(NewDatabase {
            base,
            at: datetime!(2026-12-30 10:00 +11),
        }),
        owner: Owner {
            base: base.to_owned(),
            folder: "memory/readings".to_owned(),
            includes_subfolders: true,
        },
        columns: RecordColumns::try_from(template.as_object().ok_or("not a map")?)?,
        role: DatabaseRole::Primary,
    })
}

fn is_busy(error: &RecordsError) -> bool {
    matches!(error, RecordsError::Busy { .. })
}

fn entries(records: &mut SqliteRecords) -> Result<Vec<RecordEntry>, RecordsError> {
    records.patiently(|records| records.entries(), is_busy)
}

thread_local! {
    /// What this thread's test clock reads.
    static NOW: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn test_clock() -> Instant {
    NOW.get().unwrap_or_else(Instant::now)
}

fn pass(time: Duration) {
    NOW.set(Some(test_clock() + time));
}

/// Short enough that the one wait SQLite itself makes costs the test nothing.
const WAIT: Duration = Duration::from_millis(1);

#[test]
fn a_wait_lasts_five_seconds_outside_the_tests() {
    assert_eq!(Terms::REAL.timeout, Duration::from_secs(5));
}

#[test]
fn the_wait_returns_once_its_time_has_passed() {
    NOW.set(Some(Instant::now()));
    on_terms(Terms {
        timeout: WAIT,
        now: test_clock,
    });
    let file = Path::new("a locked database");
    asked(file, true);

    pass(WAIT.saturating_sub(Duration::from_nanos(1)));
    assert_eq!(wait_for(file), Duration::ZERO);
    pass(Duration::from_nanos(1));
    assert_eq!(wait_for(file), WAIT);
    asked(file, false);
}

#[test]
fn a_lock_is_waited_for_once_and_again_only_after_it_has_cleared() -> Result<(), Box<dyn Error>> {
    NOW.set(Some(Instant::now()));
    on_terms(Terms {
        timeout: WAIT,
        now: test_clock,
    });
    let state = tempfile::tempdir()?;
    let mut records = SqliteRecords::create(database(state.path())?)?;
    let id = database(state.path())?.id;
    let file = crate::database_file(state.path(), &id);
    assert_eq!(wait_for(&file), WAIT);
    let holder = Connection::open(&file)?;
    holder.execute_batch("BEGIN EXCLUSIVE")?;

    let refusal = database_summary(state.path(), &id).err().map(|error| error.code());

    assert_eq!(refusal, Some("records/database-busy"));
    assert_eq!(wait_for(&file), Duration::ZERO);
    assert_eq!(wait_for(&file.with_extension("other")), WAIT);
    // Every other way of asking is as quick, and none of them restores the wait while the lock is held.
    assert_eq!(inspect_database(state.path(), &id), DatabaseCondition::Busy);
    assert!(SqliteRecords::open(database(state.path())?).is_err());
    assert!(entries(&mut records).is_err_and(|error| is_busy(&error)));
    assert_eq!(wait_for(&file), Duration::ZERO);

    holder.execute_batch("ROLLBACK")?;
    assert_eq!(entries(&mut records)?, []);
    assert_eq!(wait_for(&file), WAIT);
    Ok(())
}
