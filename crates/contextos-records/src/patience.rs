//! How long to wait for a database that another process has locked. A lock is usually gone in a moment, so the first
//! question waits for it. Once that wait has run out, further questions are answered at once until the lock clears:
//! a walk over thousands of records asks of each one, and would otherwise wait anew every time.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rusqlite::ErrorCode;

/// How long to wait for a lock, and how long after a refusal the next question is still answered at once.
pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// When each database that is locked last refused. One that has answered since is not here.
static REFUSED: Mutex<BTreeMap<PathBuf, Instant>> = Mutex::new(BTreeMap::new());

fn refused() -> MutexGuard<'static, BTreeMap<PathBuf, Instant>> {
    REFUSED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How long the next question to the database at `file` may wait for a lock.
pub(crate) fn wait_for(file: &Path) -> Duration {
    match refused().get(file) {
        Some(last) if last.elapsed() < BUSY_TIMEOUT => Duration::ZERO,
        _ => BUSY_TIMEOUT,
    }
}

/// Takes note of whether the database at `file` was still locked when it was asked.
pub(crate) fn asked(file: &Path, locked: bool) {
    let mut refused = refused();
    if locked {
        refused.insert(file.to_path_buf(), Instant::now());
    } else {
        refused.remove(file);
    }
}

/// As [`asked`], from what SQLite returned.
pub(crate) fn heard<T>(file: &Path, answer: rusqlite::Result<T>) -> rusqlite::Result<T> {
    let locked = answer.as_ref().err().is_some_and(|error| {
        matches!(
            error.sqlite_error_code(),
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
        )
    });
    asked(file, locked);
    answer
}

#[cfg(test)]
#[path = "patience_test.rs"]
mod tests;
