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
