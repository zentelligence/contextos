//! A listing that hands over the fields of the records it shows asks the record store for the folder once.

mod record_support;

use contextos_core::{ListsVault, VaultEntry, VaultEntryKind};
use contextos_fs::{FsError, default_hidden_patterns};
use record_support::{TestResult, Vault};

fn vault() -> Result<Vault, Box<dyn std::error::Error>> {
    let vault = Vault::within(tempfile::tempdir()?, default_hidden_patterns())?;
    std::fs::create_dir_all(vault.directory.path().join("notes/deeper"))?;
    for path in ["notes/plain.md", "notes/kept.md"] {
        std::fs::write(vault.directory.path().join(path), "on disk\n")?;
    }
    vault.records.seed("notes/kept.md", "Kept\n");
    vault.records.seed("notes/held.md", "Held\n");
    vault.records.seed("notes/shelf/top/book.md", "Book\n");
    Ok(vault)
}

fn named(entries: &[VaultEntry]) -> Vec<(&str, VaultEntryKind)> {
    entries.iter().map(|entry| (entry.name.as_str(), entry.kind)).collect()
}

#[test]
fn a_listing_with_fields_asks_once_for_the_folder_and_never_for_every_record() -> TestResult {
    let vault = vault()?;
    let folder = vault.path("notes")?;
    let asked = vault.records.calls();

    let listing = vault.filesystem.list_with_fields(&folder)?;

    assert_eq!(
        (
            vault.records.folder_listings(),
            vault.records.lists(),
            vault.records.calls()
        ),
        (1, 0, asked)
    );
    assert_eq!(
        named(&listing.entries),
        [
            ("deeper", VaultEntryKind::Directory),
            ("shelf", VaultEntryKind::Directory),
            ("held.md", VaultEntryKind::File),
            ("kept.md", VaultEntryKind::File),
            ("plain.md", VaultEntryKind::File),
        ]
    );
    let mut titles: Vec<(&str, Option<&str>)> = listing
        .fields
        .iter()
        .map(|(name, fields)| (name.as_str(), fields.get("title").and_then(serde_json::Value::as_str)))
        .collect();
    titles.sort_unstable();
    assert_eq!(titles, [("held.md", Some("Held")), ("kept.md", Some("Kept"))]);
    Ok(())
}

#[test]
fn a_listing_with_fields_shows_what_an_ordinary_listing_shows() -> TestResult {
    let vault = vault()?;
    // Hidden from every listing by the default patterns.
    for hidden in [".git", "notes/.contextos"] {
        std::fs::create_dir(vault.directory.path().join(hidden))?;
    }
    for folder in [".", "notes", "notes/shelf", "notes/shelf/top"] {
        let folder = vault.path(folder)?;

        let listing = vault.filesystem.list_with_fields(&folder)?;

        assert_eq!(listing.entries, vault.filesystem.list(&folder)?, "{folder:?}");
    }
    Ok(())
}

#[test]
fn a_listing_with_fields_of_what_is_no_folder_is_refused_as_an_ordinary_one_is() -> TestResult {
    let vault = vault()?;
    for missing in ["notes/none", "notes/plain.md", "notes/held.md"] {
        let path = vault.path(missing)?;

        let refused = vault.filesystem.list_with_fields(&path);
        let ordinary = vault.filesystem.list(&path);

        let code = |result: Result<(), FsError>| result.err().map(|error| error.code());
        assert_eq!(code(refused.map(drop)), code(ordinary.map(drop)), "{missing}");
    }
    Ok(())
}
