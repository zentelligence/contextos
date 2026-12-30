//! What a walk makes of a folder this process may not enter.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use contextos_core::{VaultPath, VaultPathInput, VaultRoot, VaultRootInput, VaultSet};

use crate::{Filesystem, FilesystemConfig, FsLimits, SearchFilesRequest};

type BoxError = Box<dyn std::error::Error>;

fn closed(folder: &Path, mode: u32) -> Result<bool, BoxError> {
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode))?;
    // Permissions do not keep root out.
    Ok(std::fs::read_dir(folder).is_err() || std::fs::metadata(folder.join(".")).is_err())
}

fn open(folder: &Path) -> Result<(), BoxError> {
    Ok(std::fs::set_permissions(
        folder,
        std::fs::Permissions::from_mode(0o755),
    )?)
}

/// A vault holding a note in each of `folders`, hiding `private`.
fn vault(folders: &[&str]) -> Result<(tempfile::TempDir, Filesystem, VaultPath), BoxError> {
    let directory = tempfile::tempdir()?;
    for folder in folders {
        std::fs::create_dir_all(directory.path().join(folder))?;
        std::fs::write(directory.path().join(folder).join("note.md"), "note\n")?;
    }
    let roots = VaultSet::try_from(vec![VaultRoot::try_from(VaultRootInput {
        path: directory.path().to_path_buf(),
        managed: true,
        name: Some("vault".to_owned()),
    })?])?;
    let root = VaultPath::try_from(VaultPathInput {
        roots: &roots,
        raw: ".",
    })?;
    let filesystem = Filesystem::try_from(FilesystemConfig {
        roots,
        limits: vec![FsLimits {
            max_read_bytes: 1024,
            max_batch_files: 8,
        }],
        hidden: vec![vec!["private".to_owned()]],
        atomic_write_guard: None,
    })?;
    Ok((directory, filesystem, root))
}

fn notes(path: &VaultPath) -> SearchFilesRequest {
    SearchFilesRequest {
        path: path.clone(),
        pattern: "**/*.md".to_owned(),
        exclude_patterns: Vec::new(),
        max_results: usize::MAX,
    }
}

#[test]
fn every_folder_that_cannot_be_entered_is_named_but_for_the_hidden_ones() -> Result<(), BoxError> {
    for mode in [0o000, 0o444] {
        let (directory, filesystem, root) = vault(&["open", "shut", "open/deep", "private"])?;
        let folders = ["shut", "open/deep", "private"].map(|folder| directory.path().join(folder));
        let mut kept_out = true;
        for folder in &folders {
            kept_out &= closed(folder, mode)?;
        }

        let found = filesystem.unentered_folders(&root);
        for folder in &folders {
            open(folder)?;
        }

        if kept_out {
            assert_eq!(found?, ["open/deep", "shut"], "{mode:o}");
        }
    }
    Ok(())
}

#[test]
fn a_search_passes_over_what_it_cannot_enter_only_when_asked_to() -> Result<(), BoxError> {
    let (directory, filesystem, root) = vault(&["open", "shut", "private"])?;
    let shut = directory.path().join("shut");
    let private = directory.path().join("private");
    if !(closed(&shut, 0o000)? & closed(&private, 0o000)?) {
        open(&shut)?;
        return open(&private);
    }

    let refused = filesystem.search_files(&notes(&root));
    let passed = filesystem.passing_over_unentered().search_files(&notes(&root));
    open(&shut)?;
    open(&private)?;

    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(passed?, ["open/note.md"]);
    Ok(())
}
