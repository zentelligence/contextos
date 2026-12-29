//! Reading many files of one folder asks the record store about the folder once, not about each file.

mod record_support;

use contextos_core::ReadsVault;
use contextos_fs::{FsError, ReadTextRequest};
use record_support::{TestResult, Vault};

const PLAIN: [&str; 3] = ["notes/a.md", "notes/b.md", "notes/c.md"];

fn vault_of_notes() -> Result<Vault, Box<dyn std::error::Error>> {
    let vault = Vault::new()?;
    std::fs::create_dir_all(vault.directory.path().join("notes/deeper"))?;
    for path in PLAIN.into_iter().chain(["notes/deeper/d.md"]) {
        std::fs::write(vault.directory.path().join(path), "on disk\n")?;
    }
    Ok(vault)
}

#[test]
fn files_of_a_folder_no_record_can_be_in_are_read_without_asking_about_each() -> TestResult {
    let vault = vault_of_notes()?;
    let walk = vault.filesystem.walk_folder(&vault.path("notes")?);
    let asked = vault.records.calls();

    for path in PLAIN {
        let request = ReadTextRequest {
            path: vault.path(path)?,
            limit: None,
        };
        assert_eq!(vault.filesystem.read_text_in(&walk, &request)?.content, "on disk\n");
        let read = vault.filesystem.read_optional_text_in(&walk, &request.path)?;
        assert_eq!(read.map(|text| text.content).as_deref(), Some("on disk\n"));
    }

    assert_eq!(vault.records.calls(), asked);
    Ok(())
}

#[test]
fn a_walk_speaks_for_no_file_outside_its_own_folder() -> TestResult {
    let vault = vault_of_notes()?;
    let walk = vault.filesystem.walk_folder(&vault.path("notes")?);
    let asked = vault.records.calls();

    let request = ReadTextRequest {
        path: vault.path("notes/deeper/d.md")?,
        limit: None,
    };
    vault.filesystem.read_text_in(&walk, &request)?;

    assert_eq!(vault.records.calls(), asked + 1);
    Ok(())
}

/// A file that has gone may have become a record since the walk began.
#[test]
fn a_file_gone_during_a_walk_is_asked_about() -> TestResult {
    let vault = vault_of_notes()?;
    let walk = vault.filesystem.walk_folder(&vault.path("notes")?);
    vault.records.seed("notes/a.md", "a record\n");
    std::fs::remove_file(vault.directory.path().join("notes/a.md"))?;

    let request = ReadTextRequest {
        path: vault.path("notes/a.md")?,
        limit: None,
    };
    let read = vault.filesystem.read_text_in(&walk, &request)?;
    let missing = vault.filesystem.read_text_in(
        &walk,
        &ReadTextRequest {
            path: vault.path("notes/none.md")?,
            limit: None,
        },
    );

    assert_eq!(read.content, "a record\n");
    assert!(matches!(missing, Err(FsError::NotFound { .. })));
    Ok(())
}

/// The next walk sees what has changed since the last.
#[test]
fn a_record_made_between_two_walks_is_read_by_the_second() -> TestResult {
    let vault = vault_of_notes()?;
    let folder = vault.path("notes")?;
    let request = ReadTextRequest {
        path: vault.path("notes/a.md")?,
        limit: None,
    };
    let first = vault.filesystem.walk_folder(&folder);
    assert_eq!(vault.filesystem.read_text_in(&first, &request)?.content, "on disk\n");

    vault.records.seed("notes/a.md", "a record\n");
    let second = vault.filesystem.walk_folder(&folder);

    assert_eq!(vault.filesystem.read_text_in(&second, &request)?.content, "a record\n");
    Ok(())
}
