use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::*;
use crate::test_support::{Readings, TestResult, bases, code};
use crate::{Access, VaultDatabase};

fn sqlite(state: &Path, sql: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let file = database_file(state);
    rusqlite::Connection::open(&file)?.execute_batch(sql)?;
    Ok(file)
}

#[test]
fn what_is_not_a_readable_database_is_told_apart() -> TestResult {
    let state = tempfile::tempdir()?;
    assert!(matches!(inspect_database(state.path()), DatabaseCondition::Missing));

    let file = database_file(state.path());
    std::fs::write(
        &file,
        b"not a database, however long this line of text is made to be so",
    )?;
    assert!(matches!(inspect_database(state.path()), DatabaseCondition::Damaged));

    for short in [&b"x"[..], b"not one"] {
        std::fs::write(&file, short)?;
        assert!(
            matches!(inspect_database(state.path()), DatabaseCondition::Damaged),
            "{short:?}"
        );
    }

    std::fs::write(&file, b"")?;
    assert!(matches!(inspect_database(state.path()), DatabaseCondition::Empty));

    std::fs::remove_file(&file)?;
    std::fs::create_dir(&file)?;
    assert!(matches!(inspect_database(state.path()), DatabaseCondition::Unreadable));
    Ok(())
}

#[test]
fn a_sound_database_tells_its_bases() -> TestResult {
    let readings = Readings::new()?;

    let found = inspect_database(readings.directory.path());

    assert_eq!(found, DatabaseCondition::Sound(bases(&readings.database)?));
    Ok(())
}

#[test]
fn another_layout_and_a_lock_are_not_damage() -> TestResult {
    let state = tempfile::tempdir()?;
    let file = sqlite(state.path(), "CREATE TABLE other (value); PRAGMA user_version = 99;")?;
    assert!(matches!(
        inspect_database(state.path()),
        DatabaseCondition::Incompatible
    ));

    let mut holder = child("condition::tests::child_holds_the_database_until_told", &file)?
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut said = BufReader::new(holder.stdout.take().ok_or("no output")?);
    let mut line = String::new();
    while !line.contains(HELD) {
        line.clear();
        assert_ne!(said.read_line(&mut line)?, 0, "the child never held the database");
    }
    let found = inspect_database(state.path());
    drop(holder.stdin.take());
    let mut rest = String::new();
    said.read_to_string(&mut rest)?;
    assert!(holder.wait()?.success(), "{rest}");
    assert!(matches!(found, DatabaseCondition::Busy), "{found:?}");
    Ok(())
}

/// Names the database a test run as a child process is to act on. Unset, those tests do nothing.
const CHILD_DATABASE: &str = "CONTEXTOS_RECORDS_CHILD_DATABASE";
/// What the holding child says once it has its lock.
const HELD: &str = "the database is held";

/// This test binary, set to run one of the child tests on `file`. Whether another process can lock a database is only
/// shown by another process: within one, SQLite answers from its own bookkeeping, not from the lock the host holds.
fn child(test: &str, file: &Path) -> Result<Command, std::io::Error> {
    let mut command = Command::new(std::env::current_exe()?);
    command.args(["--exact", test, "--nocapture"]).env(CHILD_DATABASE, file);
    Ok(command)
}

fn child_database() -> Option<OsString> {
    std::env::var_os(CHILD_DATABASE)
}

#[test]
fn child_holds_the_database_until_told() -> TestResult {
    let Some(file) = child_database() else { return Ok(()) };
    let holder = rusqlite::Connection::open(file)?;
    holder.execute_batch("BEGIN EXCLUSIVE")?;
    let mut out = std::io::stdout();
    writeln!(out, "{HELD}")?;
    out.flush()?;
    std::io::stdin().read_to_end(&mut Vec::new())?;
    Ok(())
}

#[test]
fn child_finds_the_database_locked() -> TestResult {
    let Some(file) = child_database() else { return Ok(()) };
    let other = rusqlite::Connection::open(file)?;
    other.busy_timeout(std::time::Duration::ZERO)?;
    let begun = other.execute_batch("BEGIN IMMEDIATE");
    assert_eq!(
        begun.err().and_then(|error| error.sqlite_error_code()),
        Some(ErrorCode::DatabaseBusy)
    );
    Ok(())
}

type Look = fn(&Readings) -> TestResult;

#[test]
fn looking_at_a_database_leaves_this_processes_write_lock_in_place() -> TestResult {
    let looks: [(&str, Look); 5] = [
        ("inspect_database", |readings| {
            let found = inspect_database(readings.directory.path());
            assert!(matches!(found, DatabaseCondition::Sound(_)), "{found:?}");
            Ok(())
        }),
        ("bases", |readings| {
            bases(&readings.database)?;
            Ok(())
        }),
        ("record_paths", |readings| {
            readings.database.record_paths(&readings.id)?;
            Ok(())
        }),
        ("open", |readings| {
            readings.again()?;
            Ok(())
        }),
        ("open to look", |readings| {
            bases(&VaultDatabase::open(readings.directory.path(), Access::Look)?)?;
            Ok(())
        }),
    ];
    let mut lost = Vec::new();
    for (name, look) in looks {
        let readings = Readings::new()?;
        let file = database_file(readings.directory.path());
        let writer = rusqlite::Connection::open(&file)?;
        writer.execute_batch("BEGIN IMMEDIATE; UPDATE bases SET revision = revision + 1")?;

        look(&readings)?;

        let output = child("condition::tests::child_finds_the_database_locked", &file)?.output()?;
        let report = String::from_utf8_lossy(&output.stdout);
        assert!(report.contains("running 1 test"), "{report}");
        if !output.status.success() {
            lost.push(name);
        }
    }
    assert!(lost.is_empty(), "the write lock was lost by {lost:?}");
    Ok(())
}

/// Every file in `folder` with its bytes.
fn files(folder: &Path) -> Result<BTreeMap<OsString, Vec<u8>>, std::io::Error> {
    std::fs::read_dir(folder)?
        .map(|entry| {
            let entry = entry?;
            Ok((entry.file_name(), std::fs::read(entry.path())?))
        })
        .collect()
}

#[test]
fn looking_at_a_file_that_is_no_database_changes_nothing_beside_it() -> TestResult {
    for beside in [&["-journal"][..], &["-wal"], &["-journal", "-wal"], &[]] {
        // A folder name holding what a URI would read as syntax, as far as Windows allows it in a name.
        let root = tempfile::tempdir()?;
        let state = root.path().join(if cfg!(windows) {
            "a state #1 100%"
        } else {
            "a state #1 100%?"
        });
        std::fs::create_dir(&state)?;
        let file = database_file(&state);
        std::fs::write(
            &file,
            b"not a database, however long this line of text is made to be so",
        )?;
        for suffix in beside {
            let mut name = file.as_os_str().to_owned();
            name.push(suffix);
            std::fs::write(name, [0_u8; 32])?;
        }
        let before = files(&state)?;

        assert!(matches!(inspect_database(&state), DatabaseCondition::Damaged));
        assert_eq!(files(&state)?, before, "inspecting, beside {beside:?}");
        let refused = code(VaultDatabase::open(&state, Access::Look));
        assert_eq!(refused, Some("records/database-damaged"), "beside {beside:?}");
        assert_eq!(files(&state)?, before, "opening, beside {beside:?}");
    }
    Ok(())
}

#[test]
fn a_database_opened_to_look_is_read_and_left_byte_for_byte() -> TestResult {
    let mut readings = Readings::new()?;
    readings
        .records()?
        .insert(&crate::test_support::reading("R-001", "next"), crate::test_support::T0)?;
    let before = files(readings.directory.path())?;

    let mut looking = VaultDatabase::open(readings.directory.path(), Access::Look)?;
    let records = looking.records_of(&readings.id, &readings.columns)?;
    assert_eq!(records.records_under("", true)?.len(), 1);
    let mut records = looking.records_of(&readings.id, &readings.columns)?;
    let refused = records.delete_paths(&[crate::test_support::path_of("R-001")]);

    assert_eq!(code(refused), Some("records/storage"));
    assert_eq!(files(readings.directory.path())?, before);
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_database_that_permission_refuses_is_unreadable_and_not_damaged() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let readings = Readings::new()?;
    let state = readings.directory.path();
    let file = database_file(state);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000))?;
    // Nothing is refused a privileged user, so there is nothing to observe as one.
    if std::fs::File::open(&file).is_ok() {
        return Ok(());
    }

    assert!(matches!(inspect_database(state), DatabaseCondition::Unreadable));
    assert_eq!(code(crate::test_support::open(state)), Some("records/storage"));
    Ok(())
}

#[test]
fn a_journal_still_to_be_played_back_is_neither_played_nor_taken_for_damage() -> TestResult {
    let state = tempfile::tempdir()?;
    let file = sqlite(state.path(), "CREATE TABLE other (value);")?;
    let journal = PathBuf::from(format!("{}-journal", file.display()));
    std::fs::write(&journal, [1_u8; 64])?;
    let before = (std::fs::read(&file)?, std::fs::read(&journal)?);

    assert!(matches!(inspect_database(state.path()), DatabaseCondition::Interrupted));
    assert_eq!((std::fs::read(&file)?, std::fs::read(&journal)?), before);

    // The journal may restore the start of a file, so a spoilt start beside one is not yet damage.
    std::fs::write(&file, "not a database ".repeat(400))?;
    assert!(matches!(inspect_database(state.path()), DatabaseCondition::Interrupted));
    assert_eq!(
        code(VaultDatabase::open(state.path(), Access::Look)),
        Some("records/database-interrupted")
    );
    Ok(())
}
