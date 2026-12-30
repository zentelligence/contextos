use contextos_core::VaultRoot;

use super::*;

#[test]
fn same_vault_root_always_resolves_to_the_same_key() {
    let first = vault_state_key(Path::new("vaults/vault"));
    let second = vault_state_key(Path::new("vaults/vault"));
    assert_eq!(first, second);
}

#[test]
fn different_vault_roots_resolve_to_different_keys() {
    let vault = vault_state_key(Path::new("vaults/vault"));
    let other = vault_state_key(Path::new("vaults/other"));
    assert_ne!(vault, other);
}

#[test]
fn key_is_a_lowercase_sha256_hex_digest() {
    let key = vault_state_key(Path::new("vaults/vault"));
    assert_eq!(key.len(), 64);
    assert!(key.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
}

#[test]
fn default_directory_is_scoped_under_the_state_root_and_a_vaults_segment() {
    let state_root = Path::new("state-root");
    let resolved = vault_state_directory(state_root, Path::new("vaults/vault"));
    assert!(resolved.starts_with(state_root.join("vaults")));
}

#[test]
fn default_state_root_is_a_hidden_directory_under_the_home_directory_not_a_platform_app_data_directory() {
    let home_dir = Path::new("/home/example");
    let resolved = default_state_root(home_dir);
    assert_eq!(resolved, home_dir.join(".contextos"));
}

#[test]
fn override_uses_an_absolute_path_exactly() -> Result<(), Box<dyn std::error::Error>> {
    let vault_root = tempfile::tempdir()?;
    let custom_state = tempfile::tempdir()?;

    let resolved = resolve_state_directory(Some(custom_state.path()), vault_root.path())?;

    assert_eq!(resolved, custom_state.path());
    Ok(())
}

#[test]
fn override_resolves_a_relative_path_against_the_vault_root() -> Result<(), Box<dyn std::error::Error>> {
    let vault_root = tempfile::tempdir()?;

    let resolved = resolve_state_directory(Some(Path::new(".contextos")), vault_root.path())?;

    assert_eq!(resolved, vault_root.path().join(".contextos"));
    Ok(())
}

/// A configuration over two vaults, whose folders can then be set.
fn two_vaults(home: &Path) -> Result<Vec<VaultConfig>, Box<dyn std::error::Error>> {
    ["one", "two"]
        .into_iter()
        .map(|name| {
            let root = home.join(name);
            std::fs::create_dir_all(&root)?;
            let mut vault = VaultConfig::from(root);
            vault.state_directory = Some(home.join("state").join(name));
            vault.sqlite_directory = Some(home.join("sqlite").join(name));
            Ok(vault)
        })
        .collect()
}

fn directories(vaults: &[VaultConfig]) -> Result<Vec<VaultDirectories>, Box<dyn std::error::Error>> {
    let roots = vaults
        .iter()
        .map(|vault| VaultRoot::try_from(vault.path.clone()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(vault_directories(vaults, roots.iter())
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?)
}

#[test]
fn the_default_database_folder_is_a_sibling_of_the_state_folders_under_the_same_key() {
    let root = Path::new("state-root");
    let vault = Path::new("vaults/vault");

    let state = vault_state_directory(root, vault);
    let sqlite = vault_sqlite_directory(root, vault);

    assert_eq!(sqlite.parent(), Some(root.join("sqlite").as_path()));
    assert_eq!(sqlite.file_name(), state.file_name());
}

#[test]
fn a_database_folder_resolves_by_the_rules_of_the_state_folder() -> Result<(), Box<dyn std::error::Error>> {
    let vault = tempfile::tempdir()?;
    let elsewhere = tempfile::tempdir()?;

    let relative = resolve_sqlite_directory(Some(Path::new("data")), vault.path())?;
    let absolute = resolve_sqlite_directory(Some(elsewhere.path()), vault.path())?;

    assert_eq!(relative, vault.path().join("data"));
    assert_eq!(absolute, elsewhere.path());
    Ok(())
}

#[test]
fn a_database_folder_inside_any_vaults_state_directory_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    for within in ["state/one", "state/one/databases", "state/two/databases"] {
        let mut vaults = two_vaults(home.path())?;
        vaults[0].sqlite_directory = Some(home.path().join(within));

        let refused = check_sqlite_directories(&vaults);

        assert!(
            matches!(&refused, Err(ConfigError::SqliteDirectoryInState { .. })),
            "{within}: {refused:?}"
        );
    }
    Ok(())
}

#[test]
fn two_vaults_may_not_share_a_database_folder() -> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let mut vaults = two_vaults(home.path())?;
    assert!(check_sqlite_directories(&vaults).is_ok());
    vaults[1].sqlite_directory = vaults[0].sqlite_directory.clone();

    let refused = check_sqlite_directories(&vaults);

    assert!(
        matches!(&refused, Err(ConfigError::SqliteDirectoryShared { .. })),
        "{refused:?}"
    );
    Ok(())
}

#[test]
fn a_default_database_folder_inside_an_overridden_state_directory_is_not_used() -> Result<(), Box<dyn std::error::Error>>
{
    let home = tempfile::tempdir()?;
    let mut vaults = two_vaults(home.path())?;
    let default = resolve_sqlite_directory(None, &vaults[0].path)?;
    let above = default.parent().and_then(Path::parent).ok_or("no parent")?;
    vaults[0].sqlite_directory = None;
    vaults[1].state_directory = Some(above.to_path_buf());

    assert!(check_sqlite_directories(&vaults).is_ok());
    let found = directories(&vaults)?;

    assert_eq!(found[0].sqlite, None);
    assert_eq!(found[1].sqlite, vaults[1].sqlite_directory);
    Ok(())
}

/// A vault folder under a temporary directory, with a symbolic link to it.
#[cfg(unix)]
fn linked_vault(home: &Path) -> Result<(PathBuf, PathBuf), Box<dyn std::error::Error>> {
    let (real, link) = (home.join("real"), home.join("link"));
    std::fs::create_dir_all(&real)?;
    std::os::unix::fs::symlink(&real, &link)?;
    Ok((real, link))
}

/// The folders used are keyed to the resolved root, so every rule about them must be too.
#[cfg(unix)]
#[test]
fn a_database_folder_in_the_state_of_a_vault_configured_through_a_link_is_refused()
-> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let (real, link) = linked_vault(home.path())?;
    let state = resolve_state_directory(None, VaultRoot::try_from(real)?.path())?;
    let mut vault = VaultConfig::from(link);
    vault.sqlite_directory = Some(state.join("databases"));

    let refused = check_sqlite_directories(&[vault]);

    assert!(
        matches!(&refused, Err(ConfigError::SqliteDirectoryInState { .. })),
        "{refused:?}"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_database_of_a_vault_configured_through_a_link_is_sealed_where_it_is_kept() -> Result<(), Box<dyn std::error::Error>>
{
    let home = tempfile::tempdir()?;
    let (real, link) = linked_vault(home.path())?;
    let database = resolve_sqlite_directory(None, VaultRoot::try_from(real)?.path())?;
    let config = Config::try_from(vec![link])?;

    let roots = VaultSet::try_from(&config)?;

    assert!(roots.seals(&resolved(&database).join(DATABASE_NAME)), "{database:?}");
    Ok(())
}

/// A file system that ignores case takes two spellings for one folder, so both are taken to be one everywhere.
#[test]
fn database_folders_are_compared_without_regard_to_case() -> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let mut vaults = two_vaults(home.path())?;
    vaults[0].sqlite_directory = Some(home.path().join("State/One/databases"));
    let refused = check_sqlite_directories(&vaults);
    assert!(
        matches!(&refused, Err(ConfigError::SqliteDirectoryInState { .. })),
        "{refused:?}"
    );
    assert_eq!(directories(&vaults)?[0].sqlite, None);

    vaults[0].sqlite_directory = Some(home.path().join("kept/Data"));
    vaults[1].sqlite_directory = Some(home.path().join("kept/data"));
    let refused = check_sqlite_directories(&vaults);
    assert!(
        matches!(&refused, Err(ConfigError::SqliteDirectoryShared { .. })),
        "{refused:?}"
    );
    Ok(())
}
