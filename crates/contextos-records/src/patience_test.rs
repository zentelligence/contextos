use super::*;

use std::cell::Cell;

use crate::test_support::{Readings, TestResult, open};
use crate::{DatabaseCondition, RecordEntry, RecordsError, database_file, inspect_database};
use rusqlite::Connection;

fn is_busy(error: &RecordsError) -> bool {
    matches!(error, RecordsError::Busy)
}

fn entries(readings: &mut Readings) -> Result<Vec<RecordEntry>, RecordsError> {
    let (id, columns) = (&readings.id, &readings.columns);
    readings
        .database
        .patiently(|database| database.records_of(id, columns)?.entries(), is_busy)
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
fn a_lock_is_waited_for_once_and_again_only_after_it_has_cleared() -> TestResult {
    NOW.set(Some(Instant::now()));
    on_terms(Terms {
        timeout: WAIT,
        now: test_clock,
    });
    let mut readings = Readings::new()?;
    let file = database_file(readings.directory.path());
    assert_eq!(wait_for(&file), WAIT);
    let holder = Connection::open(&file)?;
    holder.execute_batch("BEGIN EXCLUSIVE")?;

    let refusal = open(readings.directory.path()).err().map(|error| error.code());

    assert_eq!(refusal, Some("records/database-busy"));
    assert_eq!(wait_for(&file), Duration::ZERO);
    assert_eq!(wait_for(&file.with_extension("other")), WAIT);
    // Every other way of asking is as quick, and none of them restores the wait while the lock is held.
    assert_eq!(inspect_database(readings.directory.path()), DatabaseCondition::Busy);
    assert!(open(readings.directory.path()).is_err());
    assert!(entries(&mut readings).is_err_and(|error| is_busy(&error)));
    assert_eq!(wait_for(&file), Duration::ZERO);

    holder.execute_batch("ROLLBACK")?;
    assert_eq!(entries(&mut readings)?, []);
    assert_eq!(wait_for(&file), WAIT);
    Ok(())
}

/// What is asked before an operation must not spend a wait of its own, or a locked database is waited for twice.
#[test]
fn asking_whether_the_database_has_changed_spends_the_one_wait_for_a_lock() -> TestResult {
    NOW.set(Some(Instant::now()));
    on_terms(Terms {
        timeout: WAIT,
        now: test_clock,
    });
    let readings = Readings::new()?;
    let file = database_file(readings.directory.path());
    let holder = Connection::open(&file)?;
    holder.execute_batch("BEGIN EXCLUSIVE")?;

    let refusal = readings.database.data_version().err().map(|error| error.code());

    assert_eq!(refusal, Some("records/database-busy"));
    assert_eq!(wait_for(&file), Duration::ZERO);

    holder.execute_batch("ROLLBACK")?;
    readings.database.data_version()?;
    assert_eq!(wait_for(&file), WAIT);
    Ok(())
}

#[test]
fn an_operation_that_finds_the_database_locked_spends_the_one_wait() -> TestResult {
    NOW.set(Some(Instant::now()));
    on_terms(Terms {
        timeout: WAIT,
        now: test_clock,
    });
    let mut readings = Readings::new()?;
    let file = database_file(readings.directory.path());
    assert_eq!(wait_for(&file), WAIT);

    let refused = readings
        .database
        .patiently(|_| Err::<(), _>(RecordsError::Busy), is_busy);

    assert!(refused.is_err_and(|error| is_busy(&error)));
    assert_eq!(wait_for(&file), Duration::ZERO);
    readings.database.patiently(|_| Ok::<_, RecordsError>(()), is_busy)?;
    assert_eq!(wait_for(&file), WAIT);
    Ok(())
}
