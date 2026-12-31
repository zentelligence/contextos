//! Comparing a path with the folders and names sealed against it.

use super::*;
use crate::{VaultPathInput, VaultRoot};

type BoxError = Box<dyn std::error::Error>;

/// A vault with one folder sealed and, in another, every name that begins `records.sqlite`.
fn sealed_vault() -> Result<(tempfile::TempDir, VaultSet), BoxError> {
    let directory = tempfile::Builder::new().prefix("vault").tempdir()?;
    let root = VaultRoot::try_from(directory.path().to_path_buf())?;
    let roots = VaultSet::try_from(vec![root])?
        .sealing(&directory.path().join("kept/state"))?
        .sealing_names(&directory.path().join("data"), "records.sqlite")?;
    Ok((directory, roots))
}

fn refusal(roots: &VaultSet, raw: &str) -> Option<&'static str> {
    VaultPath::try_from(VaultPathInput { roots, raw })
        .err()
        .map(|error| error.code())
}

#[test]
fn names_that_byte_comparison_settles_are_not_lowercased() -> Result<(), BoxError> {
    let (_directory, roots) = sealed_vault()?;
    let before = LOWERED.get();

    for open in [
        "notes/a.md",
        "kept/Other/a.md",
        "data/Notes.md",
        "data/sub/records.sqlite",
    ] {
        assert_eq!(refusal(&roots, open), None, "{open}");
    }
    for sealed in ["kept/STATE/a.md", "data/Records.SQLite-journal"] {
        assert_eq!(refusal(&roots, sealed), Some("path/sealed"), "{sealed}");
    }

    assert_eq!(LOWERED.get(), before);
    Ok(())
}

/// A file system that ignores case opens a sealed folder under another spelling, in any alphabet, and the Kelvin sign
/// is a capital of `k`.
#[test]
fn a_sealed_name_spelled_in_another_case_is_refused_in_any_alphabet() -> Result<(), BoxError> {
    let directory = tempfile::Builder::new().prefix("vault").tempdir()?;
    let root = VaultRoot::try_from(directory.path().to_path_buf())?;
    let roots = VaultSet::try_from(vec![root])?
        .sealing(&directory.path().join("Ärger/kept"))?
        .sealing_names(&directory.path().join("data"), "Ωk.sqlite")?;

    for sealed in [
        "ärger/KEPT/a.md",
        "ÄRGER/\u{212A}ept",
        "data/ωK.SQLITE",
        "data/Ω\u{212A}.sqlite-journal",
    ] {
        assert_eq!(refusal(&roots, sealed), Some("path/sealed"), "{sealed}");
    }
    for open in ["Arger/kept", "data/Ω.sqlite", "data/ok.sqlite"] {
        assert_eq!(refusal(&roots, open), None, "{open}");
    }
    Ok(())
}

#[test]
fn a_folder_that_holds_nothing_sealed_is_compared_once_however_many_entries_it_has() -> Result<(), BoxError> {
    let (directory, roots) = sealed_vault()?;
    std::fs::create_dir(directory.path().join("notes"))?;
    let notes = VaultPath::try_from(VaultPathInput {
        roots: &roots,
        raw: "notes",
    })?;
    let before = COMPARED.get();

    let entries = roots.entries_in(&notes);
    let once = COMPARED.get();
    for name in ["a.md", "b.md", "records.sqlite", "state"] {
        assert!(!entries.seals(name), "{name}");
    }

    assert!(once > before);
    assert_eq!(COMPARED.get(), once);
    Ok(())
}

#[test]
fn the_entries_of_a_folder_holding_something_sealed_are_each_judged_as_their_paths_are() -> Result<(), BoxError> {
    let (_directory, roots) = sealed_vault()?;
    let path = |raw: &str| VaultPath::try_from(VaultPathInput { roots: &roots, raw });

    for (folder, sealed, open) in [
        ("data", "Records.SQLite-journal", "notes.md"),
        ("kept", "STATE", "other"),
        (".", "", "kept"),
    ] {
        let folder = path(folder)?;
        let entries = roots.entries_in(&folder);
        assert!(!entries.seals(open), "{open}");
        if !sealed.is_empty() {
            assert!(entries.seals(sealed), "{sealed}");
        }
    }
    Ok(())
}
