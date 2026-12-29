use std::cell::RefCell;
use std::error::Error;
use std::path::{Path, PathBuf};

use super::*;
use crate::database_ids;

type TestResult = Result<(), Box<dyn Error>>;

const FIRST: &str = "0123456789abcdef0123456789abcdef";
const SECOND: &str = "fedcba9876543210fedcba9876543210";

fn id(text: &str) -> Result<DatabaseId, crate::InvalidDatabaseId> {
    DatabaseId::try_from(text)
}

fn marker(state: &Path, name: &str) -> PathBuf {
    state.join("records").join(name)
}

fn owner(base: &str) -> Owner {
    Owner {
        base: base.to_owned(),
        folder: "memory/a list".to_owned(),
        includes_subfolders: true,
    }
}

/// The text of a marker holding [`owner`].
fn written(base: &str) -> String {
    format!("base: {base}\nfolder: memory/a list\nsubfolders: true\n")
}

fn code<T>(result: Result<T, RecordsError>) -> Option<&'static str> {
    result.err().map(|error| error.code())
}

/// Places files as the host does, noting each step.
#[derive(Default)]
struct Watched(RefCell<Vec<(&'static str, PathBuf)>>);

impl PlacesFiles for Watched {
    fn keep(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        HostFiles.keep(from, to)
    }

    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        self.0.borrow_mut().push(("rename", to.to_path_buf()));
        HostFiles.rename(from, to)
    }

    fn settle(&self, directory: &Path) -> std::io::Result<()> {
        self.0.borrow_mut().push(("settle", directory.to_path_buf()));
        HostFiles.settle(directory)
    }
}

#[test]
fn every_marked_database_is_listed_with_its_base_and_no_marker_is_a_database() -> TestResult {
    let state = tempfile::tempdir()?;
    assert_eq!(primaries(state.path())?, []);
    assert!(
        std::fs::read_dir(state.path())?.next().is_none(),
        "looking made something"
    );

    mark_primary(state.path(), &id(SECOND)?, &owner("memory/b.base"))?;
    mark_primary(state.path(), &id(FIRST)?, &owner("memory/A list, of 100%.base"))?;

    assert_eq!(
        primaries(state.path())?,
        [
            PrimaryMarker {
                id: id(FIRST)?,
                owner: owner("memory/A list, of 100%.base")
            },
            PrimaryMarker {
                id: id(SECOND)?,
                owner: owner("memory/b.base")
            },
        ]
    );
    assert!(database_ids(state.path())?.is_empty());
    Ok(())
}

#[test]
fn a_marker_is_on_the_disk_under_its_name_and_marking_it_again_writes_nothing() -> TestResult {
    let state = tempfile::tempdir()?;
    let records = state.path().join("records");
    let name = marker(state.path(), &format!("{FIRST}.primary"));
    let files = Watched::default();

    mark_with(&files, state.path(), &id(FIRST)?, &owner("a.base"))?;
    assert_eq!(
        files.0.take(),
        [
            ("rename", name.clone()),
            ("settle", records.clone()),
            ("settle", state.path().to_path_buf())
        ]
    );

    mark_with(&files, state.path(), &id(FIRST)?, &owner("a.base"))?;
    assert_eq!(files.0.take(), []);

    mark_with(&files, state.path(), &id(FIRST)?, &owner("moved/a.base"))?;
    assert_eq!(files.0.take(), [("rename", name.clone()), ("settle", records)]);
    assert_eq!(std::fs::read_to_string(name)?, written("moved/a.base"));
    assert_eq!(std::fs::read_dir(state.path().join("records"))?.count(), 1);
    Ok(())
}

#[test]
fn a_marker_that_says_no_owner_is_an_error_and_never_passed_over() -> TestResult {
    let long = written(&format!("{}.base", "a".repeat(9000)));
    let good = format!("{FIRST}.primary");
    let text = written("a.base");
    let unended = text.trim_end().to_owned();
    let extra = format!("{text}more: 1\n");
    let blank = format!("{text}\n");
    for (name, held) in [
        (good.as_str(), &b""[..]),
        (&good, b"a.base"),
        (&good, unended.as_bytes()),
        (&good, extra.as_bytes()),
        (&good, blank.as_bytes()),
        (&good, b"base: a.base\nfolder: a\n"),
        (&good, b"folder: a\nbase: a.base\nsubfolders: true\n"),
        (&good, b"base: a.base\nfolder: a\nsubfolders: yes\n"),
        (&good, b"base: a.base\r\nfolder: a\r\nsubfolders: true\r\n"),
        (&good, b"base: a.md\nfolder: a\nsubfolders: true\n"),
        (&good, b"base: /a.base\nfolder: a\nsubfolders: true\n"),
        (&good, b"base: ../a.base\nfolder: a\nsubfolders: true\n"),
        (&good, b"base: a.base\nfolder: a/../b\nsubfolders: true\n"),
        (&good, b"base: b\\a.base\nfolder: a\nsubfolders: true\n"),
        (&good, b"base: \xff.base\nfolder: a\nsubfolders: true\n"),
        (&good, long.as_bytes()),
        ("not-an-id.primary", text.as_bytes()),
    ] {
        let state = tempfile::tempdir()?;
        mark_primary(state.path(), &id(SECOND)?, &owner("b.base"))?;
        std::fs::write(marker(state.path(), name), held)?;

        assert_eq!(
            code(primaries(state.path())),
            Some("records/invalid-marker"),
            "{name} holding {held:?}"
        );
    }
    Ok(())
}

#[test]
fn a_marker_removed_is_gone_and_removing_none_is_no_error() -> TestResult {
    let state = tempfile::tempdir()?;
    unmark(state.path(), &id(FIRST)?)?;
    mark_primary(state.path(), &id(FIRST)?, &owner("a.base"))?;

    unmark(state.path(), &id(FIRST)?)?;

    assert_eq!(primaries(state.path())?, []);
    Ok(())
}

#[test]
fn a_marker_that_cannot_be_read_is_an_error() -> TestResult {
    let state = tempfile::tempdir()?;
    std::fs::create_dir_all(marker(state.path(), &format!("{FIRST}.primary")))?;

    assert_eq!(code(primaries(state.path())), Some("records/storage"));
    assert_eq!(
        code(mark_primary(state.path(), &id(FIRST)?, &owner("a.base"))),
        Some("records/storage")
    );
    Ok(())
}

#[test]
fn nothing_is_marked_for_what_is_no_base() -> TestResult {
    let state = tempfile::tempdir()?;

    let refused = mark_primary(state.path(), &id(FIRST)?, &owner("../a.base"));

    assert_eq!(code(refused), Some("records/invalid-marker"));
    assert!(std::fs::read_dir(state.path())?.next().is_none());
    Ok(())
}
