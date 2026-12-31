//! A base of records whose sidecar no longer holds its id while the database cannot be used: what the contract tests
//! about that do to the vault, and what must be unchanged afterwards.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use contextos_mcp::ContextOsServer;

use super::record_lost::{files, record_state};
use super::record_vault::{BoxError, RecordVault};

pub const SIDECAR: &str = "memory/reading.md";

/// Takes every line starting with `key` out of the note at `relative`.
pub fn strip(vault: &RecordVault, relative: &str, key: &str) -> Result<(), BoxError> {
    let held = vault.file(relative)?;
    let kept: String = held
        .lines()
        .filter(|line| !line.starts_with(key))
        .flat_map(|line| [line, "\n"])
        .collect();
    assert_ne!(held, kept, "{held}");
    vault.put(relative, &kept)
}

/// What is wrong with a database.
#[derive(Clone, Copy, Debug)]
pub enum Fault {
    Missing,
    Damaged,
    Locked,
}

pub const FAULTS: [Fault; 3] = [Fault::Missing, Fault::Damaged, Fault::Locked];

impl Fault {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Missing => "records/database-missing",
            Self::Damaged => "records/database-damaged",
            Self::Locked => "records/database-busy",
        }
    }

    /// Makes the database at `file` so, returning the lock to be held for as long as it is to stay so.
    pub fn put(self, file: &PathBuf) -> Result<Option<rusqlite::Connection>, BoxError> {
        match self {
            Self::Missing => std::fs::remove_file(file)?,
            Self::Damaged => std::fs::write(file, super::record_lost::GARBAGE)?,
            Self::Locked => {
                let holder = rusqlite::Connection::open(file)?;
                holder.execute_batch("BEGIN EXCLUSIVE")?;
                return Ok(Some(holder));
            }
        }
        Ok(None)
    }

    /// As [`Self::put`], while `server` runs over `vault`, returning the server to go on with as
    /// [`RecordVault::lose_under`] does.
    pub fn put_under(
        self,
        vault: &RecordVault,
        server: ContextOsServer,
        start: impl FnOnce(&RecordVault) -> Result<ContextOsServer, BoxError>,
    ) -> Result<(ContextOsServer, Option<rusqlite::Connection>), BoxError> {
        match self {
            Self::Missing => Ok((vault.lose_under(server, start)?, None)),
            Self::Damaged | Self::Locked => Ok((server, self.put(&vault.database())?)),
        }
    }
}

/// The record databases and the vault's files.
pub type State = (BTreeMap<PathBuf, Vec<u8>>, BTreeMap<PathBuf, Vec<u8>>);

/// The vault's files and its record databases, to be compared after calls that must change neither.
pub fn state(vault: &RecordVault) -> Result<State, BoxError> {
    Ok((files(vault.vault.path())?, record_state(vault)?))
}
