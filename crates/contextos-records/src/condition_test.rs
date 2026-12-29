use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::*;
use crate::identity::database_file;
use crate::{Owner, RecordColumns, RecordDatabase, SqliteRecords, database_summary, record_paths};

const ID: &str = "0123456789abcdef0123456789abcdef";

fn id() -> DatabaseId {
    DatabaseId::try_from(ID).unwrap_or_else(|_| unreachable!())
}

fn file(state: &Path) -> Result<PathBuf, std::io::Error> {
    let file = database_file(state, &id());
    std::fs::create_dir_all(state.join("records"))?;
    Ok(file)
}

fn sqlite(state: &Path, sql: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let file = file(state)?;
    rusqlite::Connection::open(&file)?.execute_batch(sql)?;
    Ok(file)
}

#[test]
fn what_is_not_a_readable_database_is_told_apart() -> Result<(), Box<dyn std::error::Error>> {
    let state = tempfile::tempdir()?;
    assert!(matches!(
        inspect_database(state.path(), &id()),
        DatabaseCondition::Missing
    ));

    let file = file(state.path())?;
    std::fs::write(
        &file,
        b"not a database, however long this line of text is made to be so",
    )?;
    assert!(matches!(
        inspect_database(state.path(), &id()),
        DatabaseCondition::Damaged
    ));

    for short in [&b"x"[..], b"not one"] {
        std::fs::write(&file, short)?;
        assert!(
            matches!(inspect_database(state.path(), &id()), DatabaseCondition::Damaged),
            "{short:?}"
        );
    }

    std::fs::write(&file, b"")?;
    assert!(matches!(
        inspect_database(state.path(), &id()),
        DatabaseCondition::Empty
    ));

    std::fs::remove_file(&file)?;
    std::fs::create_dir(&file)?;
    assert!(matches!(
        inspect_database(state.path(), &id()),
        DatabaseCondition::Unreadable
    ));
    Ok(())
}

#[test]
fn another_layout_and_a_lock_are_not_damage() -> Result<(), Box<dyn std::error::Error>> {
    let state = tempfile::tempdir()?;
    let file = sqlite(state.path(), "CREATE TABLE other (value); PRAGMA user_version = 99;")?;
    assert!(matches!(
        inspect_database(state.path(), &id()),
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
    let found = inspect_database(state.path(), &id());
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
fn child_holds_the_database_until_told() -> Result<(), Box<dyn std::error::Error>> {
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
fn child_finds_the_database_locked() -> Result<(), Box<dyn std::error::Error>> {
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

fn record_database(state: &Path) -> Result<RecordDatabase, Box<dyn std::error::Error>> {
    let template = serde_json::json!({"columns": {"state": {"type": "text"}}});
    Ok(RecordDatabase {
        state_directory: state.to_path_buf(),
        id: id(),
        owner: Owner {
            base: "reading.base".to_owned(),
            folder: "reading".to_owned(),
            includes_subfolders: false,
        },
        columns: RecordColumns::try_from(template.as_object().ok_or("not a map")?)?,
        role: crate::DatabaseRole::Primary,
    })
}

type Look = fn(&Path) -> Result<(), Box<dyn std::error::Error>>;

#[test]
fn looking_at_a_database_leaves_this_processes_write_lock_in_place() -> Result<(), Box<dyn std::error::Error>> {
    let looks: [(&str, Look); 4] = [
        ("inspect_database", |state| {
            let found = inspect_database(state, &id());
            assert!(matches!(found, DatabaseCondition::Sound(_)), "{found:?}");
            Ok(())
        }),
        ("database_summary", |state| {
            database_summary(state, &id())?;
            Ok(())
        }),
        ("record_paths", |state| {
            record_paths(state, &id())?;
            Ok(())
        }),
        ("SqliteRecords::open", |state| {
            SqliteRecords::open(record_database(state)?)?;
            Ok(())
        }),
    ];
    let mut lost = Vec::new();
    for (name, look) in looks {
        let state = tempfile::tempdir()?;
        drop(SqliteRecords::create(record_database(state.path())?)?);
        let file = database_file(state.path(), &id());
        let writer = rusqlite::Connection::open(&file)?;
        writer.execute_batch("BEGIN IMMEDIATE; UPDATE owner SET revision = revision + 1")?;

        look(state.path())?;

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
fn looking_at_a_file_that_is_no_database_changes_nothing_beside_it() -> Result<(), Box<dyn std::error::Error>> {
    for beside in [&["-journal"][..], &["-wal"], &["-journal", "-wal"], &[]] {
        // A folder name holding what a URI would read as syntax.
        let root = tempfile::tempdir()?;
        let state = root.path().join("a state #1 100%?");
        let file = file(&state)?;
        std::fs::write(
            &file,
            b"not a database, however long this line of text is made to be so",
        )?;
        for suffix in beside {
            let mut name = file.as_os_str().to_owned();
            name.push(suffix);
            std::fs::write(name, [0_u8; 32])?;
        }
        let folder = state.join("records");
        let before = files(&folder)?;

        assert!(matches!(inspect_database(&state, &id()), DatabaseCondition::Damaged));
        assert_eq!(files(&folder)?, before, "inspecting, beside {beside:?}");
        let refused = database_summary(&state, &id()).err().map(|error| error.code());
        assert_eq!(refused, Some("records/database-damaged"), "beside {beside:?}");
        assert_eq!(files(&folder)?, before, "summarising, beside {beside:?}");
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_database_that_permission_refuses_is_unreadable_and_not_damaged() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt as _;

    let state = tempfile::tempdir()?;
    drop(SqliteRecords::create(record_database(state.path())?)?);
    let file = database_file(state.path(), &id());
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000))?;
    // Nothing is refused a privileged user, so there is nothing to observe as one.
    if std::fs::File::open(&file).is_ok() {
        return Ok(());
    }

    assert!(matches!(
        inspect_database(state.path(), &id()),
        DatabaseCondition::Unreadable
    ));
    let refused = database_summary(state.path(), &id()).err().map(|error| error.code());
    assert_eq!(refused, Some("records/storage"));
    Ok(())
}

#[test]
fn a_journal_still_to_be_played_back_is_neither_played_nor_taken_for_damage() -> Result<(), Box<dyn std::error::Error>>
{
    let state = tempfile::tempdir()?;
    let file = sqlite(state.path(), "CREATE TABLE other (value);")?;
    let journal = PathBuf::from(format!("{}-journal", file.display()));
    std::fs::write(&journal, [1_u8; 64])?;
    let before = (std::fs::read(&file)?, std::fs::read(&journal)?);

    assert!(matches!(
        inspect_database(state.path(), &id()),
        DatabaseCondition::Interrupted
    ));
    assert_eq!((std::fs::read(&file)?, std::fs::read(&journal)?), before);

    // The journal may restore the start of a file, so a spoilt start beside one is not yet damage.
    std::fs::write(&file, "not a database ".repeat(400))?;
    assert!(matches!(
        inspect_database(state.path(), &id()),
        DatabaseCondition::Interrupted
    ));
    Ok(())
}
