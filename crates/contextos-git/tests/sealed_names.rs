//! Git takes up no file whose name is sealed, however the name is cased, and takes up everything beside it.

use std::error::Error;
use std::path::Path;

use contextos_core::{VaultRoot, VaultRootInput, VaultSet};
use contextos_git::{Git2Vault, Git2VaultConfig};
use git2::Repository;

mod support;

#[test]
fn the_first_commit_leaves_out_every_sealed_name_in_any_case() -> Result<(), Box<dyn Error>> {
    let vault = tempfile::tempdir()?;
    let folder = vault.path().join("data [1]");
    std::fs::create_dir(&folder)?;
    let sealed = ["bases.sqlite", "BASES.SQLite-journal", "bases.sqlite.rebuild"];
    for name in sealed.iter().chain(&["note.md", "bases.md"]) {
        std::fs::write(folder.join(name), "x\n")?;
    }
    let root = VaultRoot::try_from(VaultRootInput {
        path: vault.path().to_path_buf(),
        managed: true,
        name: Some("vault".to_owned()),
    })?;
    let git = Git2Vault::try_from(Git2VaultConfig {
        root: root.clone(),
        roots: VaultSet::try_from(vec![root.clone()])?.sealing_names(&folder, "bases.sqlite")?,
        clock: support::FixedClock,
        author_name: "Context OS MCP".to_owned(),
        author_email: "mcp@contextos.local".to_owned(),
        allow_destructive_restore: false,
        protected_restore_paths: Vec::new(),
    })?;

    git.initialise(&support::writer(&root)?)?;

    let repository = Repository::open(vault.path())?;
    let tree = repository.head()?.peel_to_tree()?;
    let held = |name: &str| tree.get_path(&Path::new("data [1]").join(name)).is_ok();
    assert!(held("note.md") && held("bases.md"));
    for name in sealed {
        assert!(!held(name), "{name} was committed");
    }
    Ok(())
}

/// A vault with a database in the folder of it named `folder`, and Git over it with that database sealed.
#[cfg(unix)]
fn vault_keeping_a_database_in(
    folder: &std::ffi::OsStr,
) -> Result<(tempfile::TempDir, Git2Vault<support::FixedClock>, VaultRoot), Box<dyn Error>> {
    let vault = tempfile::tempdir()?;
    let folder = vault.path().join(folder);
    std::fs::create_dir(&folder)?;
    for name in ["bases.sqlite", "note.md"] {
        std::fs::write(folder.join(name), "x\n")?;
    }
    let root = VaultRoot::try_from(VaultRootInput {
        path: vault.path().to_path_buf(),
        managed: true,
        name: Some("vault".to_owned()),
    })?;
    let git = Git2Vault::try_from(Git2VaultConfig {
        root: root.clone(),
        roots: VaultSet::try_from(vec![root.clone()])?.sealing_names(&folder, "bases.sqlite")?,
        clock: support::FixedClock,
        author_name: "Context OS MCP".to_owned(),
        author_email: "mcp@contextos.local".to_owned(),
        allow_destructive_restore: false,
        protected_restore_paths: Vec::new(),
    })?;
    Ok((vault, git, root))
}

/// A backslash is part of a name on Unix, not a separator.
#[cfg(unix)]
#[test]
fn a_database_in_a_folder_named_with_a_backslash_is_left_out() -> Result<(), Box<dyn Error>> {
    for folder in ["da\\ta", "data\\", "a\\*b"] {
        let (vault, git, root) = vault_keeping_a_database_in(folder.as_ref())?;

        git.initialise(&support::writer(&root)?)?;

        let repository = Repository::open(vault.path())?;
        let tree = repository.head()?.peel_to_tree()?;
        let held = |name: &str| tree.get_path(&Path::new(folder).join(name)).is_ok();
        assert!(held("note.md"), "{folder}");
        assert!(!held("bases.sqlite"), "{folder}: the database was committed");
    }
    Ok(())
}

/// Refused rather than committed: no ignore rule can name the folder.
#[cfg(target_os = "linux")]
#[test]
fn a_database_in_a_folder_no_ignore_rule_can_name_is_never_committed() -> Result<(), Box<dyn Error>> {
    use std::os::unix::ffi::OsStrExt;
    for folder in [&b"od\xff"[..], b"two\nlines"] {
        let (vault, git, root) = vault_keeping_a_database_in(std::ffi::OsStr::from_bytes(folder))?;

        let refused = git.initialise(&support::writer(&root)?);

        assert_eq!(refused.err().map(|error| error.code()), Some("git/init"), "{folder:?}");
        let repository = Repository::open(vault.path());
        let committed = repository.is_ok_and(|repository| repository.head().is_ok());
        assert!(!committed, "{folder:?}: something was committed");
    }
    Ok(())
}
