use std::cell::Cell;
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use time::OffsetDateTime;

use super::*;
use crate::test_support::{READINGS, TestResult, base_id, bases, code, location, reading, reading_columns, register};
use crate::{
    BaseId, BaseRole, CopyChanges, DatabaseCondition, NewBase, Rebuild, VaultDatabase, database_file, inspect_database,
};

const GARBAGE: &[u8] = b"not a database, however long this line of text is made to be so";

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

/// Places files as the host does, noting each step and the file it gave a name to.
#[derive(Default)]
struct Noting(std::cell::RefCell<Vec<(&'static str, PathBuf)>>);

impl PlacesFiles for Noting {
    fn keep(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.0.borrow_mut().push(("keep", from.to_path_buf()));
        HostFiles.keep(from, to)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.0.borrow_mut().push(("rename", from.to_path_buf()));
        HostFiles.rename(from, to)
    }

    fn settle(&self, directory: &Path) -> io::Result<()> {
        self.0.borrow_mut().push(("settle", directory.to_path_buf()));
        HostFiles.settle(directory)
    }
}

/// Builds the database that is to take the place of the lost one, holding the base of readings.
fn build(state: &Path) -> Result<(Rebuild, BaseId), Box<dyn std::error::Error>> {
    let mut rebuild = Rebuild::begin(state)?;
    let columns = reading_columns()?;
    let id = base_id(READINGS);
    rebuild.database().add_base(
        NewBase {
            id: &id,
            location: &location(READINGS),
            role: BaseRole::Primary,
            columns: &columns,
        },
        CopyChanges::default(),
        |_| Ok::<_, RecordsError>(()),
    )?;
    Ok((rebuild, id))
}

fn install(state: &Path, files: &dyn PlacesFiles) -> Result<Vec<PathBuf>, Box<dyn std::error::Error>> {
    let (rebuild, id) = build(state)?;
    Ok(rebuild.install(files, &id, OffsetDateTime::UNIX_EPOCH)?)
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
    let live = database_file(state.path());
    std::fs::write(&live, GARBAGE)?;
    std::fs::write(suffixed(&live, "-journal"), JOURNAL)?;
    std::fs::write(suffixed(&live, "-wal"), WAL)?;
    Ok(state)
}

#[test]
fn stopped_at_any_step_the_refusal_stands_or_the_new_database_does_and_every_file_is_kept() -> TestResult {
    for stop in 0.. {
        let state = damaged()?;
        let (rebuild, id) = build(state.path())?;
        let files = StopsAt {
            stop,
            step: Cell::new(0),
        };

        let placed = rebuild.install(&files, &id, OffsetDateTime::UNIX_EPOCH);

        let kept = contents(state.path())?;
        for bytes in [GARBAGE, JOURNAL, WAL] {
            assert!(kept.contains(bytes), "step {stop} lost {bytes:?}");
        }
        match inspect_database(state.path()) {
            DatabaseCondition::Damaged => {
                assert!(placed.is_err(), "step {stop}");
                // And the whole can be done again.
                install(state.path(), &HostFiles)?;
                assert!(matches!(inspect_database(state.path()), DatabaseCondition::Sound(_)));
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
fn what_is_set_aside_is_named_apart_each_time_and_after_the_database() -> TestResult {
    let state = damaged()?;
    let first = install(state.path(), &HostFiles)?;
    std::fs::write(database_file(state.path()), GARBAGE)?;

    let second = install(state.path(), &HostFiles)?;

    assert_eq!(first.len(), 3, "{first:?}");
    assert_eq!(second.len(), 1, "{second:?}");
    assert!(!first.contains(&second[0]), "{first:?} {second:?}");
    for path in first.iter().chain(&second) {
        assert!(path.exists());
        let name = path.file_name().ok_or("no name")?.to_string_lossy();
        assert!(name.starts_with("bases.sqlite.damaged-"), "{name}");
    }
    Ok(())
}

#[test]
fn a_database_that_is_missing_is_placed_with_nothing_set_aside() -> TestResult {
    let state = tempfile::tempdir()?;

    let kept = install(state.path(), &HostFiles)?;

    assert_eq!(kept, [] as [PathBuf; 0]);
    let names: Vec<_> = std::fs::read_dir(state.path())?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<_, _>>()?;
    assert_eq!(names, ["bases.sqlite"]);
    Ok(())
}

#[test]
fn a_database_that_can_be_read_is_never_replaced() -> TestResult {
    // Refused at the start, and again if it can be read by the time the new one is to take its place.
    let state = damaged()?;
    let (rebuild, id) = build(state.path())?;
    let live = database_file(state.path());
    for suffix in ["", "-journal", "-wal"] {
        std::fs::remove_file(suffixed(&live, suffix))?;
    }
    drop(VaultDatabase::open_or_create(state.path())?);
    let held = std::fs::read(&live)?;

    let placed = rebuild.install(&HostFiles, &id, OffsetDateTime::UNIX_EPOCH);

    assert_eq!(code(placed), Some("records/database-not-lost"));
    assert_eq!(code(Rebuild::begin(state.path())), Some("records/database-not-lost"));
    assert_eq!(std::fs::read(&live)?, held);
    Ok(())
}

#[test]
fn nothing_is_placed_that_does_not_hold_the_rebuilt_base_as_primary() -> TestResult {
    let state = damaged()?;
    let live = database_file(state.path());

    let empty = Rebuild::begin(state.path())?;
    let placed = empty.install(&HostFiles, &base_id(READINGS), OffsetDateTime::UNIX_EPOCH);
    assert_eq!(code(placed), Some("records/base-missing"));

    let mut copy = Rebuild::begin(state.path())?;
    let id = register(copy.database(), READINGS, &reading_columns()?, BaseRole::Copy)?;
    let placed = copy.install(&HostFiles, &id, OffsetDateTime::UNIX_EPOCH);

    assert_eq!(code(placed), Some("records/database-incompatible"));
    assert_eq!(std::fs::read(&live)?, GARBAGE);
    Ok(())
}

#[test]
fn a_rebuild_left_half_built_is_cleared_and_begun_again() -> TestResult {
    let state = damaged()?;
    let (mut stopped, _) = build(state.path())?;
    let columns = reading_columns()?;
    stopped
        .database()
        .records_of(&base_id(READINGS), &columns)?
        .insert(&reading("R-001", "next"), OffsetDateTime::UNIX_EPOCH)?;
    drop(stopped);
    std::fs::write(state.path().join("bases.sqlite.rebuild.new"), b"half")?;

    let mut begun = Rebuild::begin(state.path())?;

    assert_eq!(bases(begun.database())?, []);
    assert!(!state.path().join("bases.sqlite.rebuild.new").exists());
    Ok(())
}

#[test]
fn what_is_set_aside_is_flushed_before_its_place_is_taken() -> TestResult {
    let state = damaged()?;
    let live = database_file(state.path());
    let files = Noting::default();

    install(state.path(), &files)?;

    assert_eq!(
        files.0.take(),
        [
            ("rename", suffixed(&live, "-journal")),
            ("rename", suffixed(&live, "-wal")),
            ("keep", live.clone()),
            ("settle", state.path().to_path_buf()),
            ("rename", suffixed(&live, ".rebuild")),
            ("settle", state.path().to_path_buf()),
        ]
    );
    Ok(())
}
