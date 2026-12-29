use std::cell::Cell;
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use time::OffsetDateTime;

use super::*;
use crate::{DatabaseCondition, DatabaseRole, Owner, RecordColumns, RecordDatabase, SqliteRecords, inspect_database};

const ID: &str = "0123456789abcdef0123456789abcdef";
const GARBAGE: &[u8] = b"not a database, however long this line of text is made to be so";

type Outcome = Result<(), Box<dyn std::error::Error>>;

/// Places files as the host does, until the step numbered `stop`, which fails as a process stopped there would.
struct StopsAt {
    stop: usize,
    step: Cell<usize>,
}

impl StopsAt {
    fn pass(&self) -> io::Result<()> {
        let step = self.step.get();
        self.step.set(step + 1);
        if step >= self.stop {
            Err(io::Error::other("stopped"))
        } else {
            Ok(())
        }
    }
}

impl PlacesFiles for StopsAt {
    fn keep(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.pass()?;
        HostFiles.keep(from, to)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.pass()?;
        HostFiles.rename(from, to)
    }

    fn settle(&self, directory: &Path) -> io::Result<()> {
        self.pass()?;
        HostFiles.settle(directory)
    }
}

fn id() -> Result<DatabaseId, crate::InvalidDatabaseId> {
    DatabaseId::try_from(ID)
}

fn database(state: &Path) -> Result<RecordDatabase, Box<dyn std::error::Error>> {
    let template = serde_json::json!({"columns": {"state": {"type": "text"}}});
    Ok(RecordDatabase {
        state_directory: state.to_path_buf(),
        id: id()?,
        owner: Owner {
            base: "reading.base".to_owned(),
            folder: "reading".to_owned(),
            includes_subfolders: false,
        },
        columns: RecordColumns::try_from(template.as_object().ok_or("not a map")?)?,
        role: DatabaseRole::Primary,
    })
}

fn replacement(state: &Path) -> Result<Replacement, Box<dyn std::error::Error>> {
    Ok(Replacement {
        state_directory: state.to_path_buf(),
        id: id()?,
        base: "reading.base".to_owned(),
        at: OffsetDateTime::UNIX_EPOCH,
    })
}

/// Builds the database that is to take the place of the lost one.
fn build(state: &Path) -> Outcome {
    replacement(state)?.clear_staging()?;
    drop(SqliteRecords::create(database(&replacement(state)?.staging())?)?);
    Ok(())
}

fn live(state: &Path) -> PathBuf {
    state.join("records").join(format!("{ID}.sqlite"))
}

fn beside(state: &Path, suffix: &str) -> PathBuf {
    state.join("records").join(format!("{ID}.sqlite{suffix}"))
}

fn contents(folder: &Path) -> Result<BTreeSet<Vec<u8>>, io::Error> {
    std::fs::read_dir(folder)?
        .map(|entry| std::fs::read(entry?.path()))
        .collect()
}

const JOURNAL: &[u8] = &[0; 32];
const WAL: &[u8] = b"wal bytes";

fn damaged() -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let state = tempfile::tempdir()?;
    std::fs::create_dir_all(state.path().join("records"))?;
    std::fs::write(live(state.path()), GARBAGE)?;
    std::fs::write(beside(state.path(), "-journal"), JOURNAL)?;
    std::fs::write(beside(state.path(), "-wal"), WAL)?;
    Ok(state)
}

#[test]
fn stopped_at_any_step_the_refusal_stands_or_the_new_database_does_and_every_file_is_kept() -> Outcome {
    for stop in 0.. {
        let state = damaged()?;
        build(state.path())?;
        let files = StopsAt {
            stop,
            step: Cell::new(0),
        };

        let placed = replacement(state.path())?.install(&files);

        let kept = contents(&state.path().join("records"))?;
        for bytes in [GARBAGE, JOURNAL, WAL] {
            assert!(kept.contains(bytes), "step {stop} lost {bytes:?}");
        }
        let condition = inspect_database(state.path(), &id()?);
        match condition {
            DatabaseCondition::Damaged => {
                assert!(placed.is_err(), "step {stop}");
                // And the whole can be done again.
                build(state.path())?;
                replacement(state.path())?.install(&HostFiles)?;
                assert!(matches!(
                    inspect_database(state.path(), &id()?),
                    DatabaseCondition::Sound(_)
                ));
            }
            DatabaseCondition::Sound(_) => {}
            other => return Err(format!("step {stop} left {other:?}").into()),
        }
        if placed.is_ok() {
            return Ok(());
        }
    }
    Ok(())
}

#[test]
fn what_is_set_aside_is_named_apart_each_time() -> Outcome {
    let state = damaged()?;
    build(state.path())?;
    let first = replacement(state.path())?.install(&HostFiles)?;
    std::fs::write(live(state.path()), GARBAGE)?;
    build(state.path())?;

    let second = replacement(state.path())?.install(&HostFiles)?;

    assert_eq!(first.len(), 3, "{first:?}");
    assert_eq!(second.len(), 1, "{second:?}");
    assert!(!first.contains(&second[0]), "{first:?} {second:?}");
    assert!(first.iter().chain(&second).all(|path| path.exists()));
    Ok(())
}

#[test]
fn a_database_that_can_be_read_is_never_replaced() -> Outcome {
    let state = tempfile::tempdir()?;
    drop(SqliteRecords::create(database(state.path())?)?);
    let held = std::fs::read(live(state.path()))?;
    build(state.path())?;

    let placed = replacement(state.path())?.install(&HostFiles);

    assert!(matches!(placed, Err(RecordsError::Exists { .. })), "{placed:?}");
    assert_eq!(std::fs::read(live(state.path()))?, held);
    Ok(())
}

#[test]
fn nothing_is_placed_that_was_not_built() -> Outcome {
    let state = damaged()?;

    assert!(replacement(state.path())?.install(&HostFiles).is_err());
    assert_eq!(std::fs::read(live(state.path()))?, GARBAGE);
    Ok(())
}
