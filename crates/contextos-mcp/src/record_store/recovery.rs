//! Rebuilding a lost primary database from its base's notes. It is done only when asked for by name: nothing that
//! reads, writes, or starts a server does it, since a database can look lost when the vault folder has only been
//! moved, and a rebuild would then put older copies where good records could be had again.
//!
//! The notes are scanned, copied, verified, and promoted as when a base first moves to SQLite, but in a database built
//! apart, which takes the lost one's place only once it is a whole primary. So a rebuild stopped anywhere leaves the
//! base refused as it was, and is never finished by a later write. All of it happens under the vault's write lock,
//! and whether the database is lost is judged again there.

use std::path::PathBuf;
use std::sync::{Arc, PoisonError};

use contextos_core::{Clock, VaultPath, VaultRootId};
use contextos_records::{
    DatabaseCondition, DatabaseId, DatabaseRole, HostFiles, Owner, RecordDatabase, Replacement, SqliteRecords,
    inspect_database, mark_primary,
};
use thiserror::Error;

use super::VaultRecords;
use super::catalogue::Concern;
use super::declaration::{Declaration, SqliteBase};
use super::error::{RecordIssue, Unfit};
use super::health::Loss;
use super::identity::Stamp;
use super::promotion::verify;
use super::scan::Scanned;

/// Why a base's database is not rebuilt.
#[derive(Debug, Error)]
pub(crate) enum RebuildRefusal {
    #[error("{base} is not a base that keeps its records in a database")]
    NotInDatabase { base: String },
    #[error("the record database of {base} is not missing or damaged: {why}")]
    NotLost {
        base: String,
        why: &'static str,
        code: &'static str,
    },
    #[error("there are no notes in the folder of {base} to rebuild its database from")]
    NoNotes { base: String },
    #[error("the record database of {base} cannot be rebuilt: {unfit}")]
    Unfit { base: String, unfit: Unfit },
    #[error(transparent)]
    Issue(#[from] RecordIssue),
}

impl RebuildRefusal {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::NotInDatabase { .. } => "records/not-in-database",
            Self::NotLost { code, .. } => code,
            Self::NoNotes { .. } => "records/rebuild-no-notes",
            Self::Unfit { .. } => "records/import-incomplete",
            Self::Issue(issue) => issue.code(),
        }
    }
}

/// Why a database in this condition is not one to rebuild, with the stable code of that, or `None` for one that is
/// missing or damaged.
pub(crate) const fn not_lost(condition: &DatabaseCondition) -> Option<(&'static str, &'static str)> {
    match condition {
        DatabaseCondition::Missing | DatabaseCondition::Damaged => None,
        DatabaseCondition::Sound(_) => Some(("it can be read", "records/database-not-lost")),
        DatabaseCondition::Busy => Some(("another process has it locked", "records/database-busy")),
        DatabaseCondition::Interrupted => Some((
            "it was left part-way through a write, which its next use finishes",
            "records/database-interrupted",
        )),
        DatabaseCondition::Empty => Some(("the file is empty", "records/database-incompatible")),
        DatabaseCondition::Incompatible => Some((
            "it is laid out in a way this server does not know",
            "records/database-incompatible",
        )),
        DatabaseCondition::Unreadable => Some(("it cannot be read", "records/storage")),
    }
}

/// A rebuild that may be made.
pub(crate) struct Rebuildable {
    pub(crate) loss: Loss,
    /// How many notes it would be made from.
    pub(crate) notes: usize,
    pub(crate) writes_notes: bool,
    base: Arc<SqliteBase>,
    id: DatabaseId,
    scanned: Scanned,
}

/// What a rebuild did.
pub(crate) struct Rebuilt {
    pub(crate) loss: Loss,
    /// Where each file that was in the database's place is now kept.
    pub(crate) kept: Vec<PathBuf>,
    /// The paths of the records rebuilt.
    pub(crate) records: Vec<VaultPath>,
    /// The code of why the sidecar could not be given the database's id.
    pub(crate) unstamped: Option<&'static str>,
}

impl VaultRecords {
    /// What a rebuild of the base at `relative` would be made from, writing nothing.
    ///
    /// # Errors
    ///
    /// Refuses a base whose database is not missing or damaged, one with no notes or with a note its database cannot
    /// hold, and one that cannot be served.
    pub(crate) fn rebuildable(&self, root: VaultRootId, relative: &str) -> Result<Rebuildable, RebuildRefusal> {
        let name = || relative.to_owned();
        let (declared, marked) = {
            let (vault, mut catalogue) = self.catalogue(root)?;
            if vault.root.path().join(relative).is_file() {
                catalogue.watch(relative);
            }
            catalogue.refresh(vault, Concern::Every);
            let declared = catalogue
                .bases()
                .find(|(path, _)| *path == relative)
                .map(|(_, declared)| (declared.declaration.clone(), declared.copy));
            (declared, catalogue.marked(relative))
        };
        // A base refused for its marker is rebuilt under the marker's id, while its sidecar still declares what the
        // database holds.
        let marked = marked
            .filter(|marked| marked.unusable)
            .and_then(|marked| marked.database.zip(marked.sqlite));
        let declared = match &marked {
            Some((_, sqlite)) => Some((Declaration::Sqlite(Arc::clone(sqlite)), false)),
            None => declared,
        };
        let base = match declared {
            Some((_, true)) => return Err(RecordIssue::DatabaseShared { base: name() }.into()),
            Some((Declaration::Sqlite(base), false)) => base,
            Some((Declaration::Unusable(issue), false)) => return Err(RecordIssue::Held(issue).into()),
            Some((Declaration::Notes | Declaration::Copied(_), false)) | None => {
                return Err(RebuildRefusal::NotInDatabase { base: name() });
            }
        };
        self.sole_holder(root, &base)?;
        let id = match (&marked, &base.id) {
            (Some((id, _)), _) | (None, Some(id)) => Some(id.clone()),
            (None, None) => self.adoptable(root, relative)?,
        };
        let not_yet = || RebuildRefusal::NotLost {
            base: name(),
            why: "its records are still its notes, which its next write takes into a database",
            code: "records/import-incomplete",
        };
        let id = id.ok_or_else(not_yet)?;
        let (vault, _) = self.vault(root).ok_or_else(not_yet)?;
        let condition = inspect_database(vault.state_directory, &id);
        if let Some((why, code)) = not_lost(&condition) {
            return Err(RebuildRefusal::NotLost {
                base: name(),
                why,
                code,
            });
        }
        // A copy holds nothing its notes do not, and is never what a rebuild is for.
        if base.marked_copy && marked.is_none() {
            return Err(not_yet());
        }
        let loss = if condition == DatabaseCondition::Missing {
            Loss::Missing
        } else {
            Loss::Damaged
        };
        let scanned = self.scan(root, &base)?;
        if scanned.unfit != Unfit::default() {
            return Err(RebuildRefusal::Unfit {
                base: name(),
                unfit: scanned.unfit,
            });
        }
        if scanned.fit.is_empty() {
            return Err(RebuildRefusal::NoNotes { base: name() });
        }
        Ok(Rebuildable {
            loss,
            notes: scanned.fit.len(),
            writes_notes: base.notes,
            base,
            id,
            scanned,
        })
    }

    /// Rebuilds the database of the base at `relative`. The caller holds the vault's write lock.
    ///
    /// # Errors
    ///
    /// As [`Self::rebuildable`], or why the new database could not be made or put in place; either way the base is
    /// left refused as it was.
    pub(crate) fn rebuild(&self, root: VaultRootId, relative: &str) -> Result<Rebuilt, RebuildRefusal> {
        let Rebuildable {
            loss,
            base,
            id,
            scanned,
            ..
        } = self.rebuildable(root, relative)?;
        let (vault, _) = self.vault(root).ok_or_else(|| RebuildRefusal::NotInDatabase {
            base: relative.to_owned(),
        })?;
        let stamped = id.clone();
        let replacement = Replacement {
            state_directory: vault.state_directory.to_path_buf(),
            id: id.clone(),
            base: base.base.clone(),
            at: self.clock.now(),
        };
        let database = |error| RebuildRefusal::Issue(RecordIssue::Database(error));
        replacement.clear_staging().map_err(database)?;
        let mut records = SqliteRecords::create(RecordDatabase {
            state_directory: replacement.staging(),
            id,
            owner: Owner::from(base.as_ref()),
            columns: base.columns.clone(),
            role: DatabaseRole::Secondary,
        })
        .map_err(database)?;
        self.fill(&mut records, &base, &scanned)?;
        verify(&base, &records, &scanned)?;
        records.promote().map_err(database)?;
        drop(records);
        mark_primary(vault.state_directory, &replacement.id, &Owner::from(base.as_ref())).map_err(database)?;
        let kept = replacement.install(&HostFiles).map_err(database)?;
        // What was held to be said of the lost database no longer holds.
        self.unreported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(held_root, held_base, _)| *held_root != root || *held_base != base.base);
        tracing::info!("a lost record database was rebuilt from its base's notes");
        // A sidecar that lost the id, or called the database a copy, is put right. The database is in place already,
        // so a failure is one to report, and the next write to the base tries again.
        let unstamped = self
            .stamp(
                vault,
                Stamp {
                    base: &base,
                    id: &stamped,
                    copy: false,
                },
            )
            .err()
            .map(|issue| issue.code());
        let records = scanned
            .fit
            .iter()
            .filter_map(|note| vault.path(&note.record.path))
            .collect();
        Ok(Rebuilt {
            loss,
            kept,
            records,
            unstamped,
        })
    }
}
