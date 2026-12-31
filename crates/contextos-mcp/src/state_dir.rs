//! Resolves each vault's derived-state directory: the text index, its lock
//! files, the link-graph cache, and the vector store.
//!
//! Default: a hidden directory under the operator's home directory
//! (`~/.contextos`), keyed to the vault's resolved root, deliberately not a
//! platform app-data directory (`directories::ProjectDirs`) and not inside
//! the vault. Both alternatives were tried and rejected: in-vault storage
//! sits inside a directory a third-party sync tool (for example Obsidian
//! Sync) can observe or replicate, and a platform app-data directory is
//! silently diverged by Windows' per-package file virtualisation for any
//! process that inherits a host's MSIX package identity (for example
//! Claude Desktop's own stdio server), which redirects the very same
//! nominal `%LOCALAPPDATA%\contextos\...` path to a private copy under
//! `%LOCALAPPDATA%\Packages\<package>\LocalCache\Local\...` invisibly, so a
//! packaged host and an unpackaged one (the CLI, or any other MCP host)
//! end up reading and writing two unrelated stores while believing they
//! share one. The profile root itself is not subject to that
//! virtualisation on Windows, and `~/.contextos` mirrors
//! `default_config_path` (`main.rs`)'s own already-established, deliberate
//! choice to resolve under the home directory identically on every
//! platform rather than each platform's native convention. `[[vault]]
//! state_directory` overrides this per vault: a relative path resolves
//! against the vault root (opting back into in-vault storage, an
//! operator's explicit choice to accept that trade-off), an absolute path
//! is used exactly as given.
//!
//! The vault's record database is not derived state, since it cannot be built
//! again, so it is kept apart: under `~/.contextos/sqlite` by the same vault
//! key, or where `[[vault]] sqlite_directory` says, under the same path rules.
//! Everything in a state directory may be deleted, so a database is never
//! kept inside one.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use contextos_core::{PathError, VaultRoot, VaultRootInput, VaultSet, lies_within, resolve_with_missing_suffix};
use contextos_host::HostFolders;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::config::{Config, ConfigError, VaultConfig};
use crate::record_store::VaultDirectories;

/// Typed failure resolving a vault's derived-state directory.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum StateDirError {
    #[error(
        "could not resolve the operator's home directory for a vault's folders; set [[vault]] state_directory and sqlite_directory explicitly"
    )]
    HomeDirectoryUnavailable,
}

/// Resolves one vault's derived-state directory per the precedence
/// described in the module documentation.
///
/// # Errors
///
/// Returns [`StateDirError::HomeDirectoryUnavailable`] when no override is
/// configured and the platform cannot resolve a home directory to root the
/// default under.
pub(crate) fn resolve_state_directory(
    override_directory: Option<&Path>,
    vault_root: &Path,
) -> Result<PathBuf, StateDirError> {
    match override_directory {
        Some(path) if path.is_absolute() => Ok(path.to_path_buf()),
        Some(path) => Ok(vault_root.join(path)),
        None => default_state_directory(vault_root),
    }
}

/// The vaults a configuration names, with their databases sealed.
impl TryFrom<&Config> for VaultSet {
    type Error = ConfigError;

    fn try_from(value: &Config) -> Result<Self, Self::Error> {
        let roots = value
            .vaults
            .iter()
            .map(|vault| {
                VaultRoot::try_from(VaultRootInput {
                    path: vault.path.clone(),
                    managed: vault.managed,
                    name: vault.name.clone(),
                })
                .map_err(|source| ConfigError::VaultPath {
                    path: vault.path.clone(),
                    source,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        VaultSet::try_from(roots)
            .and_then(|set| sealing_databases(set, &value.vaults))
            .map_err(|source| ConfigError::VaultSet { source })
    }
}

/// The name a database and everything kept beside it begin with.
const DATABASE_NAME: &str = "bases.sqlite";

/// `set` with each vault's database sealed, which matters for one kept inside a vault: it is a file of the vault, and
/// closing one opened as a file drops the locks SQLite holds on it.
///
/// # Errors
///
/// Returns why a folder cannot be resolved.
fn sealing_databases(mut set: VaultSet, vaults: &[VaultConfig]) -> Result<VaultSet, PathError> {
    for vault in vaults {
        // A folder that cannot be found holds no database, and the server says so when it needs one.
        let Ok(directory) = resolve_sqlite_directory(vault.sqlite_directory.as_deref(), &resolved(&vault.path)) else {
            continue;
        };
        set = set.sealing_names(&directory, DATABASE_NAME)?;
    }
    Ok(set)
}

/// Resolves where one vault's record database is kept, by the path rules of [`resolve_state_directory`].
///
/// # Errors
///
/// As [`resolve_state_directory`].
pub(crate) fn resolve_sqlite_directory(
    override_directory: Option<&Path>,
    vault_root: &Path,
) -> Result<PathBuf, StateDirError> {
    if let Some(path) = override_directory {
        return resolve_state_directory(Some(path), vault_root);
    }
    let folders = HostFolders::detect().ok_or(StateDirError::HomeDirectoryUnavailable)?;
    Ok(vault_sqlite_directory(&default_state_root(folders.home()), vault_root))
}

fn vault_sqlite_directory(app_data_root: &Path, vault_root: &Path) -> PathBuf {
    app_data_root.join("sqlite").join(vault_state_key(vault_root))
}

/// A path as it is compared with another: resolved as far as it exists, and as given where it cannot be inspected. A
/// vault's folders are keyed to its root resolved in this way, so every rule about them starts from it, however the
/// vault is configured.
fn resolved(path: &Path) -> PathBuf {
    resolve_with_missing_suffix(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The state directories of every vault, resolved. One that cannot be found holds nothing.
fn state_directories_of(vaults: &[VaultConfig]) -> Vec<PathBuf> {
    vaults
        .iter()
        .filter_map(|vault| resolve_state_directory(vault.state_directory.as_deref(), &resolved(&vault.path)).ok())
        .map(|path| resolved(&path))
        .collect()
}

/// Where each vault keeps its derived state and its database, in configuration order. A default database folder that
/// falls inside some vault's state directory is given as `None`, so that only the bases that need it are refused.
///
/// Each is [`StateDirError::HomeDirectoryUnavailable`] when a default is needed and there is no home directory.
pub(crate) fn vault_directories<'a>(
    vaults: &[VaultConfig],
    roots: impl Iterator<Item = &'a VaultRoot>,
) -> Vec<Result<VaultDirectories, StateDirError>> {
    let states = state_directories_of(vaults);
    vaults
        .iter()
        .zip(roots)
        .map(|(vault, root)| {
            let state = resolve_state_directory(vault.state_directory.as_deref(), root.path())?;
            let database = resolve_sqlite_directory(vault.sqlite_directory.as_deref(), root.path())?;
            let exposed = states.iter().any(|state| lies_within(&resolved(&database), state));
            Ok(VaultDirectories {
                state,
                sqlite: (!exposed).then_some(database),
            })
        })
        .collect()
}

/// Refuses a configured database folder that lies in a state directory, or that two vaults would share.
///
/// # Errors
///
/// Returns [`ConfigError::SqliteDirectoryInState`] or [`ConfigError::SqliteDirectoryShared`].
pub(crate) fn check_sqlite_directories(vaults: &[VaultConfig]) -> Result<(), ConfigError> {
    let states = state_directories_of(vaults);
    let mut held: Vec<(PathBuf, &VaultConfig)> = Vec::new();
    for vault in vaults {
        let Ok(directory) = resolve_sqlite_directory(vault.sqlite_directory.as_deref(), &resolved(&vault.path)) else {
            continue;
        };
        let directory = resolved(&directory);
        if vault.sqlite_directory.is_some() && states.iter().any(|state| lies_within(&directory, state)) {
            return Err(ConfigError::SqliteDirectoryInState {
                vault: vault.path.clone(),
            });
        }
        let same = |other: &Path| lies_within(&directory, other) && lies_within(other, &directory);
        if let Some((_, other)) = held.iter().find(|(other, _)| same(other)) {
            return Err(ConfigError::SqliteDirectoryShared {
                vault: vault.path.clone(),
                other: other.path.clone(),
            });
        }
        held.push((directory, vault));
    }
    Ok(())
}

fn default_state_directory(vault_root: &Path) -> Result<PathBuf, StateDirError> {
    let folders = HostFolders::detect().ok_or(StateDirError::HomeDirectoryUnavailable)?;
    Ok(vault_state_directory(&default_state_root(folders.home()), vault_root))
}

/// Composes the home-directory-relative default state root; split out from
/// [`default_state_directory`] so the choice of root is testable without
/// depending on the operator's actual home directory (`AGENTS.md` test
/// standards), the same rationale [`vault_state_directory`] itself already
/// documents.
pub(crate) fn default_state_root(home_dir: &Path) -> PathBuf {
    home_dir.join(".contextos")
}

/// Pure composition of an app-data root and a vault's state-directory key;
/// split out from [`default_state_directory`] so it is testable without
/// depending on the operator's actual home directory (`AGENTS.md` test
/// standards).
fn vault_state_directory(app_data_root: &Path, vault_root: &Path) -> PathBuf {
    app_data_root.join("vaults").join(vault_state_key(vault_root))
}

/// Deterministic, collision-resistant key for a vault's resolved root
/// path: a lowercase SHA-256 hex digest, so two different vaults never
/// share a state directory and the same vault always resolves to the same
/// one.
fn vault_state_key(vault_root: &Path) -> String {
    let digest = Sha256::digest(vault_root.to_string_lossy().as_bytes());
    digest.iter().fold(String::with_capacity(64), |mut key, byte| {
        let _ = write!(key, "{byte:02x}");
        key
    })
}

#[cfg(test)]
#[path = "state_dir_test.rs"]
mod tests;
