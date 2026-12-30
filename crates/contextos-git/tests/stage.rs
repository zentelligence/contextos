use contextos_core::{OpKind, OperationEvent, Origin, VersionsVault};
use contextos_git::{Git2Vault, Git2VaultConfig};
use git2::{Repository, Status};
use tempfile::tempdir;
use time::macros::datetime;

mod support;

#[test]
fn stages_only_the_event_paths_without_disturbing_operator_staging() -> Result<(), Box<dyn std::error::Error>> {
    let vault = tempdir()?;
    std::fs::write(vault.path().join("managed.md"), "baseline\n")?;
    std::fs::write(vault.path().join("operator.md"), "baseline\n")?;
    let root = contextos_core::VaultRoot::try_from(contextos_core::VaultRootInput {
        path: vault.path().to_path_buf(),
        managed: true,
        name: Some("vault".to_owned()),
    })?;
    let writer = support::writer(&root)?;
    let git = Git2Vault::try_from(Git2VaultConfig {
        root: root.clone(),
        roots: contextos_core::VaultSet::try_from(vec![root.clone()])?,
        clock: support::FixedClock,
        author_name: "Context OS MCP".to_owned(),
        author_email: "mcp@contextos.local".to_owned(),
        allow_destructive_restore: false,
        protected_restore_paths: Vec::new(),
    })?;
    git.initialise(&writer)?;

    std::fs::write(vault.path().join("operator.md"), "operator staged\n")?;
    let repository = Repository::open(vault.path())?;
    let mut index = repository.index()?;
    index.add_path(std::path::Path::new("operator.md"))?;
    index.write()?;

    std::fs::write(vault.path().join("managed.md"), "MCP staged\n")?;
    let managed = support::vault_path(&root, "managed.md")?;
    let result = git.stage(&OperationEvent {
        kind: OpKind::Modify,
        paths: vec![managed],
        origin: Origin::Tool("fs_write_file".to_owned()),
        summary: "Overwrote managed.md (11 bytes)".to_owned(),
        at: datetime!(2026-07-18 18:30:00 +10:00),
    });

    assert_eq!(result, Ok(()));
    assert!(
        repository
            .status_file(std::path::Path::new("managed.md"))?
            .contains(Status::INDEX_MODIFIED)
    );
    assert!(
        repository
            .status_file(std::path::Path::new("operator.md"))?
            .contains(Status::INDEX_MODIFIED)
    );
    Ok(())
}

/// A backslash is part of a name on Unix, so a change to such a file is committed like any other.
#[cfg(unix)]
#[test]
fn a_change_to_a_file_named_with_a_backslash_is_committed() -> Result<(), Box<dyn std::error::Error>> {
    let vault = tempdir()?;
    let name = "da\\ta.md";
    std::fs::write(vault.path().join(name), "baseline\n")?;
    let root = contextos_core::VaultRoot::try_from(contextos_core::VaultRootInput {
        path: vault.path().to_path_buf(),
        managed: true,
        name: Some("vault".to_owned()),
    })?;
    let git = Git2Vault::try_from(Git2VaultConfig {
        root: root.clone(),
        roots: contextos_core::VaultSet::try_from(vec![root.clone()])?,
        clock: support::FixedClock,
        author_name: "Context OS MCP".to_owned(),
        author_email: "mcp@contextos.local".to_owned(),
        allow_destructive_restore: false,
        protected_restore_paths: Vec::new(),
    })?;
    git.initialise(&support::writer(&root)?)?;
    std::fs::write(vault.path().join(name), "changed\n")?;

    let staged = git.stage(&OperationEvent {
        kind: OpKind::Modify,
        paths: vec![support::vault_path(&root, name)?],
        origin: Origin::Tool("fs_write_file".to_owned()),
        summary: "Overwrote a file".to_owned(),
        at: datetime!(2026-07-18 18:30:00 +10:00),
    });
    assert_eq!(staged, Ok(()));
    git.commit(None)?;

    let repository = Repository::open(vault.path())?;
    let entry = repository
        .head()?
        .peel_to_tree()?
        .get_path(std::path::Path::new(name))?;
    assert_eq!(entry.to_object(&repository)?.peel_to_blob()?.content(), b"changed\n");
    Ok(())
}
