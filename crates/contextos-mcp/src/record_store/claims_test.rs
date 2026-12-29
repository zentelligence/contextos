use contextos_core::{
    NoSubstrateServices, Origin, RecordStore, VaultPath, VaultPathInput, WriteContent, WriteMutation,
};
use serde_json::Value;

use super::super::At;
use crate::tools::base_query::scope_records;
use crate::{Config, ContextOsServer};

type BoxError = Box<dyn std::error::Error>;

/// A vault and its state directory, with the server over them.
struct Fixture {
    vault: tempfile::TempDir,
    state: tempfile::TempDir,
    server: ContextOsServer,
}

fn server_over(vault: &std::path::Path, state: &std::path::Path) -> Result<ContextOsServer, BoxError> {
    let mut config = Config::try_from(vec![vault.to_path_buf()])?;
    config.vaults[0].state_directory = Some(state.to_path_buf());
    config.vaults[0].git.enabled = false;
    Ok(ContextOsServer::try_from(config)?)
}

fn fixture(files: &[(&str, &str)]) -> Result<Fixture, BoxError> {
    let vault = tempfile::Builder::new().prefix("vault").tempdir()?;
    let state = tempfile::tempdir()?;
    for (path, content) in files {
        place(vault.path(), path, content)?;
    }
    let server = server_over(vault.path(), state.path())?;
    Ok(Fixture { vault, state, server })
}

fn place(vault: &std::path::Path, relative: &str, content: &str) -> Result<(), BoxError> {
    let path = vault.join(relative);
    std::fs::create_dir_all(path.parent().ok_or("no parent")?)?;
    std::fs::write(path, content)?;
    Ok(())
}

fn path_of(server: &ContextOsServer, relative: &str) -> Result<VaultPath, BoxError> {
    Ok(VaultPath::try_from(VaultPathInput {
        roots: &server.roots,
        raw: if relative.is_empty() { "." } else { relative },
    })?)
}

fn questions(server: &ContextOsServer) -> Result<usize, BoxError> {
    let (_, catalogue) = server.records.catalogue(path_of(server, "notes")?.root_id())?;
    Ok(catalogue.refreshes)
}

/// How often the record store is asked while a base's notes are listed and while their folder's index is rebuilt.
fn questions_of_a_bulk_read(notes: usize) -> Result<(usize, usize), BoxError> {
    let fixture = fixture(&[("tasks.base", "filters: file.inFolder(\"notes\")\n")])?;
    for number in 0..notes {
        place(
            fixture.vault.path(),
            &format!("notes/n-{number}.md"),
            "---\nid: a\n---\n",
        )?;
    }
    let server = &fixture.server;
    let folder = path_of(server, "notes")?;
    let scope = Value::String("file.inFolder(\"notes\")".to_owned());

    let before = questions(server)?;
    let found = scope_records(&server.filesystem, &server.roots, folder.root_id(), Some(&scope))?;
    assert_eq!(found.len(), notes);
    let after_scan = questions(server)?;
    let index = server.indexes[0].as_ref().ok_or("no index service")?;
    index.rebuild_report(&folder, Origin::Tool("test".to_owned()), true, &NoSubstrateServices)?;
    let after_index = questions(server)?;

    Ok((after_scan - before, after_index - after_scan))
}

#[test]
fn a_bulk_read_of_a_folder_asks_as_often_for_many_notes_as_for_few() -> Result<(), BoxError> {
    assert_eq!(questions_of_a_bulk_read(2)?, questions_of_a_bulk_read(40)?);
    Ok(())
}

const TEMPLATE: &str = "---\ntype: book\ncolumns:\n  state: {type: text}\n---\n";
const KEYS: &str = "---\nkey_prefix: BOOK\nkey_format: '{key_prefix}-{key_id}'\nkey_prefixes:\n  BOOK: 0\n\
                    last_create: t0\nlast_update: t0\n";

fn sidecar(storage: &str) -> String {
    format!("{KEYS}{storage}---\n")
}

const SQLITE: &str = "primary: sqlite\nsecondary: none\ntemplate: '[[templates/reading]]'\n";

/// A SQLite base `bases/reading` over `data/reading`, holding one record.
fn reading() -> Result<Fixture, BoxError> {
    let fixture = fixture(&[
        ("templates/reading.md", TEMPLATE),
        ("bases/reading.base", "filters: file.inFolder(\"data/reading\")\n"),
        ("bases/reading.md", &sidecar(SQLITE)),
    ])?;
    record(&fixture.server, "data/reading/one.md")?;
    Ok(fixture)
}

fn record(server: &ContextOsServer, relative: &str) -> Result<(), BoxError> {
    RecordStore::write(
        server.records.as_ref(),
        &WriteMutation {
            path: path_of(server, relative)?,
            content: WriteContent::Text("---\nid: one\n---\n".to_owned().into()),
            expected_hash: None,
            force: false,
            origin: Origin::Tool("test".to_owned()),
        },
    )?;
    Ok(())
}

/// Whether the store has anything to say of the file at `relative` when asked of it alone.
fn claims_file(server: &ContextOsServer, relative: &str) -> Result<bool, BoxError> {
    let root = path_of(server, "bases")?.root_id();
    let asked = server.records.governing(At { root, path: relative });
    Ok(!matches!(asked, Ok(None)))
}

/// What the folder is said to hold, having checked it against what each file directly in it is told, by a store that
/// has been asked nothing before and by one that has.
fn claim(fixture: &Fixture, folder: &str) -> Result<bool, BoxError> {
    let by_folder = server_over(fixture.vault.path(), fixture.state.path())?;
    let by_file = server_over(fixture.vault.path(), fixture.state.path())?;
    let path = path_of(&by_folder, folder)?;
    let claimed = by_folder.records.any_claim_in(&path);

    let prefix = if folder.is_empty() {
        String::new()
    } else {
        format!("{folder}/")
    };
    let unmade = format!("{prefix}not-yet-made.md");
    assert_eq!(claims_file(&by_file, &unmade)?, claimed, "a new file of {folder:?}");
    let on_disk = std::fs::read_dir(fixture.vault.path().join(folder));
    for entry in on_disk.into_iter().flatten() {
        let name = entry?.file_name().into_string().map_err(|_| "not UTF-8")?;
        let file = format!("{prefix}{name}");
        assert!(claimed || !claims_file(&by_file, &file)?, "{file}");
    }
    assert_eq!(by_file.records.any_claim_in(&path), claimed, "{folder:?} when warm");
    assert_eq!(
        claims_file(&by_folder, &unmade)?,
        claimed,
        "{folder:?} after the folder"
    );
    Ok(claimed)
}

fn claimed(fixture: &Fixture, folders: &[&str]) -> Result<Vec<bool>, BoxError> {
    folders.iter().map(|folder| claim(fixture, folder)).collect()
}

#[test]
fn bases_of_notes_and_their_copies_claim_no_folder() -> Result<(), BoxError> {
    let copied = "primary: notes\nsecondary: sqlite\ntemplate: '[[templates/reading]]'\n";
    let fixture = fixture(&[
        ("templates/reading.md", TEMPLATE),
        ("bases/tasks.base", "filters: file.inFolder(\"data/tasks\")\n"),
        ("bases/reading.base", "filters: file.inFolder(\"data/reading\")\n"),
        ("bases/reading.md", &sidecar(copied)),
        ("data/tasks/one.md", "---\nid: one\n---\n"),
        ("data/reading/one.md", "---\nid: one\n---\n"),
    ])?;

    let folders = ["", "bases", "data", "data/tasks", "data/reading", "templates"];

    assert_eq!(claimed(&fixture, &folders)?, [false; 6]);
    Ok(())
}

#[test]
fn a_sqlite_base_claims_its_folder_and_those_below_it_and_no_other() -> Result<(), BoxError> {
    let fixture = reading()?;
    place(fixture.vault.path(), "data/reading/index.md", "# index\n")?;
    let folders = [
        "data/reading",
        "data/reading/below",
        "data",
        "data/readings",
        "bases",
        "",
    ];

    assert_eq!(claimed(&fixture, &folders)?, [true, true, false, false, false, false]);
    Ok(())
}

#[test]
fn a_base_of_one_folder_claims_none_below_it() -> Result<(), BoxError> {
    let fixture = fixture(&[
        ("templates/reading.md", TEMPLATE),
        ("bases/reading.base", "filters: file.folder == \"data/reading\"\n"),
        ("bases/reading.md", &sidecar(SQLITE)),
    ])?;

    assert_eq!(
        claimed(&fixture, &["data/reading", "data/reading/below"])?,
        [true, false]
    );
    Ok(())
}

/// The sidecar and definition lie among the base's own records.
#[test]
fn a_base_defined_inside_its_own_folder_claims_it() -> Result<(), BoxError> {
    let fixture = fixture(&[
        ("templates/reading.md", TEMPLATE),
        (
            "data/reading/reading.base",
            "filters: file.inFolder(\"data/reading\")\n",
        ),
        ("data/reading/reading.md", &sidecar(SQLITE)),
    ])?;

    assert_eq!(claimed(&fixture, &["data/reading", "data"])?, [true, false]);
    Ok(())
}

#[test]
fn narrower_bases_of_either_kind_leave_their_folders_claimed() -> Result<(), BoxError> {
    let fixture = reading()?;
    let vault = fixture.vault.path();
    place(
        vault,
        "bases/loose.base",
        "filters: file.inFolder(\"data/reading/loose\")\n",
    )?;
    place(
        vault,
        "bases/held.base",
        "filters: file.inFolder(\"data/reading/held\")\n",
    )?;
    place(vault, "bases/held.md", &sidecar(SQLITE))?;
    place(vault, "data/reading/loose/one.md", "---\nid: one\n---\n")?;

    let folders = ["data/reading", "data/reading/loose", "data/reading/held", "data"];

    assert_eq!(claimed(&fixture, &folders)?, [true, true, true, false]);
    Ok(())
}

#[test]
fn a_base_that_cannot_be_served_claims_its_folder() -> Result<(), BoxError> {
    let fixture = fixture(&[
        ("bases/reading.base", "filters: file.inFolder(\"data/reading\")\n"),
        ("bases/reading.md", &sidecar("primary: sqlite\n")),
    ])?;

    assert_eq!(claimed(&fixture, &["data/reading", "data"])?, [true, false]);
    Ok(())
}

#[test]
fn a_sidecar_left_without_its_definition_claims_the_records_folder() -> Result<(), BoxError> {
    let fixture = reading()?;
    std::fs::rename(
        fixture.vault.path().join("bases/reading.base"),
        fixture.vault.path().join("bases/renamed.base"),
    )?;

    assert_eq!(claimed(&fixture, &["data/reading", "data"])?, [true, false]);
    Ok(())
}

#[test]
fn a_base_and_its_copy_claim_their_folder() -> Result<(), BoxError> {
    let fixture = reading()?;
    let vault = fixture.vault.path();
    for extension in ["base", "md"] {
        std::fs::copy(
            vault.join(format!("bases/reading.{extension}")),
            vault.join(format!("bases/twin.{extension}")),
        )?;
    }

    assert_eq!(claimed(&fixture, &["data/reading", "data"])?, [true, false]);
    Ok(())
}

#[test]
fn a_base_refused_for_what_its_database_marker_says_claims_its_folder() -> Result<(), BoxError> {
    for damaged in [false, true] {
        let fixture = reading()?;
        // The sidecar no longer names the database, and in one case the database cannot be read either.
        place(fixture.vault.path(), "bases/reading.md", &sidecar(""))?;
        if damaged {
            for entry in std::fs::read_dir(fixture.state.path().join("records"))? {
                let file = entry?.path();
                if file.extension().is_some_and(|extension| extension == "sqlite") {
                    std::fs::write(file, "damaged")?;
                }
            }
        }

        assert_eq!(claimed(&fixture, &["data/reading", "data"])?, [true, false]);
    }
    Ok(())
}

#[test]
fn a_new_base_over_the_records_of_a_removed_one_claims_the_folder() -> Result<(), BoxError> {
    let fixture = reading()?;
    let vault = fixture.vault.path();
    std::fs::remove_file(vault.join("bases/reading.base"))?;
    std::fs::remove_file(vault.join("bases/reading.md"))?;
    place(vault, "bases/again.base", "filters: file.inFolder(\"data/reading\")\n")?;

    assert_eq!(claimed(&fixture, &["data/reading", "data"])?, [true, false]);
    Ok(())
}

/// Another process, or a person, declares SQLite for a base between one walk and the next.
#[test]
fn a_base_promoted_between_two_walks_is_seen_by_the_second() -> Result<(), BoxError> {
    let fixture = fixture(&[
        ("templates/reading.md", TEMPLATE),
        ("bases/reading.base", "filters: file.inFolder(\"data/reading\")\n"),
        ("bases/reading.md", &sidecar("")),
    ])?;
    let server = &fixture.server;
    let folder = path_of(server, "data/reading")?;
    assert!(!server.records.any_claim_in(&folder));

    place(fixture.vault.path(), "bases/reading.md", &sidecar(SQLITE))?;
    record(
        &server_over(fixture.vault.path(), fixture.state.path())?,
        "data/reading/one.md",
    )?;

    assert!(server.records.any_claim_in(&folder));
    let walk = server.filesystem.walk_folder(&folder);
    let read = server.filesystem.read_text_in(
        &walk,
        &contextos_fs::ReadTextRequest {
            path: path_of(server, "data/reading/one.md")?,
            limit: None,
        },
    )?;
    assert!(read.content.contains("id: one"));
    Ok(())
}
