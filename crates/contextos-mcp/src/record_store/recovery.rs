//! Rebuilding a lost base from its notes. It is done only when asked for by name: nothing that reads, writes, or
//! starts a server does it, since a database can look lost when the vault folder has only been moved, and a rebuild
//! would then put older copies where good records could be had again.
//!
//! The notes are scanned, copied, verified, and made primary as when a base first moves to SQLite. A base the sound
//! database does not have is added to it in one transaction. A missing or damaged database is replaced by one built
//! apart, holding the named base and every other base a damaged one still gives up, which takes the live name only
//! once whole. So a rebuild stopped anywhere leaves the bases refused as they were. All of it happens under the
//! vault's write lock, and whether the records are lost is judged again there.

use std::path::PathBuf;
use std::sync::{Arc, PoisonError};

use contextos_core::{Clock, VaultPath, VaultRootId};
use contextos_records::{
    BaseId, BaseLocation, BaseRecords, BaseRole, CopyChanges, DatabaseCondition, HostFiles, NewBase, NewBaseId,
    NoteCopy, Rebuild, RecordsError, Salvage, inspect_database, survey_damaged,
};
use thiserror::Error;

use super::VaultRecords;
use super::catalogue::Concern;
use super::declaration::{BaseDefinition, SqliteBase, Storage};
use super::error::{RecordIssue, Unfit};
use super::health::Loss;
use super::identity::{had_records, make_room};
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
/// missing, damaged, or sound.
const fn unusable(condition: &DatabaseCondition) -> Option<(&'static str, &'static str)> {
    match condition {
        DatabaseCondition::Missing | DatabaseCondition::Damaged | DatabaseCondition::Sound(_) => None,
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

/// What a damaged database gives up besides the named base.
#[derive(Debug, Default)]
pub(crate) struct Others {
    /// The paths of the bases copied across as they were.
    pub(crate) carried: Vec<String>,
    /// The paths of those that cannot be, which are left refused.
    pub(crate) left: Vec<String>,
    /// Whether not even the names of its bases can be read.
    pub(crate) register_unreadable: bool,
}

/// A rebuild that may be made.
pub(crate) struct Rebuildable {
    pub(crate) loss: Loss,
    /// How many notes it would be made from.
    pub(crate) notes: usize,
    pub(crate) writes_notes: bool,
    pub(crate) others: Others,
    definition: Arc<BaseDefinition>,
    id: BaseId,
    directory: PathBuf,
    scanned: Scanned,
}

/// What a rebuild did.
pub(crate) struct Rebuilt {
    pub(crate) loss: Loss,
    /// Where each file that was in the database's place is now kept.
    pub(crate) kept: Vec<PathBuf>,
    pub(crate) others: Others,
    /// The paths of the records rebuilt.
    pub(crate) records: Vec<VaultPath>,
    /// The code of why the sidecar could not be given the base's id.
    pub(crate) unstamped: Option<&'static str>,
}

/// The base a rebuild adds, with its notes.
struct Adding<'a> {
    id: &'a BaseId,
    location: &'a BaseLocation,
    base: &'a SqliteBase,
    scanned: &'a Scanned,
}

impl VaultRecords {
    /// The base at `relative` as one that declares SQLite its primary store and can be served as far as its own files
    /// go.
    fn rebuilding(&self, root: VaultRootId, relative: &str) -> Result<Arc<BaseDefinition>, RebuildRefusal> {
        let name = || relative.to_owned();
        let (_, mut catalogue) = self.catalogue(root)?;
        catalogue.watch(relative);
        drop(catalogue);
        let (_, catalogue) = self.judged(root, Concern::Every)?;
        let declared = catalogue.declared(relative);
        if let Some(issue) = declared.and_then(|declared| match &declared.declaration {
            super::declaration::Declaration::Unusable(issue)
                if !matches!(
                    issue.as_ref(),
                    RecordIssue::Unavailable { .. } | RecordIssue::BaseMissing { .. }
                ) =>
            {
                Some(Arc::clone(issue))
            }
            _ => None,
        }) {
            return Err(RecordIssue::Held(issue).into());
        }
        match catalogue.stated(relative).map(|stated| &stated.storage) {
            Some(Storage::Primary(Ok(definition))) => Ok(Arc::clone(definition)),
            Some(Storage::Primary(Err(issue)) | Storage::Refused(issue)) => {
                Err(RecordIssue::Held(Arc::clone(issue)).into())
            }
            Some(Storage::Notes | Storage::Copy(_) | Storage::Unreadable { .. }) | None => {
                Err(RebuildRefusal::NotInDatabase { base: name() })
            }
        }
    }

    /// Refuses a base whose id another base holds too: with no row to say which is the original, neither is rebuilt.
    fn refuse_shared_id(&self, root: VaultRootId, definition: &BaseDefinition) -> Result<(), RecordIssue> {
        let Some(id) = &definition.id else {
            return Ok(());
        };
        let (_, catalogue) = self.refreshed(root, Concern::Every)?;
        let shared = catalogue.bases().any(|(base, _)| {
            base != definition.base
                && catalogue
                    .stated(base)
                    .is_some_and(|stated| stated.id.valid() == Some(id))
        });
        if shared {
            return Err(RecordIssue::BaseCopied {
                base: definition.base.clone(),
                original: String::new(),
                own: None,
            });
        }
        Ok(())
    }

    /// What a rebuild of the base at `relative` would be made from, writing nothing.
    ///
    /// # Errors
    ///
    /// Refuses a base whose records are not lost, one with no notes or with a note its database cannot hold, and one
    /// that cannot be served.
    pub(crate) fn rebuildable(&self, root: VaultRootId, relative: &str) -> Result<Rebuildable, RebuildRefusal> {
        let name = || relative.to_owned();
        let definition = self.rebuilding(root, relative)?;
        self.refuse_shared_id(root, &definition)?;
        self.sole_holder(root, relative, &definition.folder)?;
        let database = self.database(root, relative)?;
        let directory = database
            .directory()
            .ok_or_else(|| RecordIssue::DirectoryInState { base: name() })?
            .to_path_buf();
        let not_lost = |why, code| RebuildRefusal::NotLost {
            base: name(),
            why,
            code,
        };
        let not_yet = || {
            not_lost(
                "its records are still its notes, which its next write takes into a database",
                "records/import-incomplete",
            )
        };
        let (vault, _) = self.vault(root).ok_or_else(not_yet)?;
        let condition = inspect_database(&directory);
        if let Some((why, code)) = unusable(&condition) {
            return Err(not_lost(why, code));
        }
        let loss = match &condition {
            DatabaseCondition::Damaged => Loss::Damaged,
            DatabaseCondition::Sound(rows) => {
                let by_id = definition
                    .id
                    .as_ref()
                    .map(|id| rows.iter().find(|row| row.base.id == *id));
                let row = by_id.unwrap_or_else(|| rows.iter().find(|row| row.base.location.path == relative));
                match row {
                    Some(row) if row.base.role == BaseRole::Copy => return Err(not_yet()),
                    Some(_) => return Err(not_lost("it can be read", "records/database-not-lost")),
                    None if definition.id.is_none() => return Err(not_yet()),
                    None => Loss::Absent,
                }
            }
            _ if had_records(vault) => Loss::Missing,
            _ => return Err(not_yet()),
        };
        let id = definition.id.clone().unwrap_or_else(|| {
            BaseId::from(NewBaseId {
                base: relative,
                at: self.clock.now(),
            })
        });
        let scanned = self.scan(
            root,
            &SqliteBase {
                definition: Arc::clone(&definition),
                row: None,
            },
        )?;
        if scanned.unfit != Unfit::default() {
            return Err(RebuildRefusal::Unfit {
                base: name(),
                unfit: scanned.unfit,
            });
        }
        if scanned.fit.is_empty() {
            return Err(RebuildRefusal::NoNotes { base: name() });
        }
        let others = if loss == Loss::Damaged {
            let salvage = survey_damaged(&directory, |row| row.id != id && row.location.path != relative)
                .map_err(RecordIssue::from)
                .map_err(|issue| issue.about(relative))?;
            Others::from(salvage)
        } else {
            Others::default()
        };
        Ok(Rebuildable {
            loss,
            notes: scanned.fit.len(),
            writes_notes: definition.notes,
            others,
            definition,
            id,
            directory,
            scanned,
        })
    }

    /// Rebuilds the base at `relative`. The caller holds the vault's write lock.
    ///
    /// # Errors
    ///
    /// As [`Self::rebuildable`], or why the records could not be put in place; either way the base is left refused as
    /// it was.
    pub(crate) fn rebuild(&self, root: VaultRootId, relative: &str) -> Result<Rebuilt, RebuildRefusal> {
        let Rebuildable {
            loss,
            definition,
            id,
            directory,
            scanned,
            mut others,
            ..
        } = self.rebuildable(root, relative)?;
        let (vault, _) = self.vault(root).ok_or_else(|| RebuildRefusal::NotInDatabase {
            base: relative.to_owned(),
        })?;
        let base = SqliteBase { definition, row: None };
        let location = BaseLocation::from(&*base.definition);
        let adding = Adding {
            id: &id,
            location: &location,
            base: &base,
            scanned: &scanned,
        };
        let failed = |error: RecordsError| RecordIssue::from(error).about(relative);
        let mut kept = Vec::new();
        if loss == Loss::Absent {
            let holders = self.holders(root)?;
            self.database(root, relative)?
                .with(super::access(), |database| {
                    let Some((database, _)) = database else {
                        return Err(RecordsError::Missing.into());
                    };
                    make_room(database, &location.path, &id, &holders)?;
                    self.add(database, &adding)
                })
                .map_err(|issue| issue.about(relative))?;
        } else {
            let mut rebuild = Rebuild::begin(&directory).map_err(failed)?;
            self.add(rebuild.database(), &adding)?;
            if loss == Loss::Damaged {
                let salvage = rebuild
                    .carry(|row| row.id != id && row.location.path != relative)
                    .map_err(failed)?;
                others = Others::from(salvage);
            }
            kept = rebuild.install(&HostFiles, &id, self.clock.now()).map_err(failed)?;
        }
        // What was held to be said of the lost records no longer holds.
        self.unreported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(held_root, held_base, _)| *held_root != root || *held_base != base.base);
        tracing::info!("a base's lost records were rebuilt from its notes");
        // A sidecar that lost the id is put right. The records are in place already, so a failure is one to report,
        // and the next write to the base tries again.
        let unstamped = self.stamp(root, relative, &id).err().map(|issue| issue.code());
        let records = scanned
            .fit
            .iter()
            .filter_map(|note| vault.path(&note.record.path))
            .collect();
        Ok(Rebuilt {
            loss,
            kept,
            others,
            records,
            unstamped,
        })
    }

    /// Adds a base to a database, filled from its notes and verified, as its primary store.
    fn add(&self, database: &mut contextos_records::VaultDatabase, adding: &Adding<'_>) -> Result<(), RecordIssue> {
        let Adding {
            id,
            location,
            base,
            scanned,
        } = adding;
        let notes: Vec<NoteCopy<'_>> = scanned
            .fit
            .iter()
            .map(|note| NoteCopy {
                record: &note.record,
                source: &note.source,
                created: note.created,
                modified: note.modified,
                copied: self.clock.now(),
            })
            .collect();
        database.add_base(
            NewBase {
                id,
                location,
                role: BaseRole::Primary,
                columns: &base.columns,
            },
            CopyChanges {
                stale: &[],
                notes: &notes,
                counts: &base.numbers,
            },
            |records: &BaseRecords<'_>| verify(base, records, scanned),
        )
    }
}

impl From<Salvage> for Others {
    fn from(salvage: Salvage) -> Self {
        let Salvage::Bases(bases) = salvage else {
            return Self {
                register_unreadable: true,
                ..Self::default()
            };
        };
        let (carried, left): (Vec<_>, Vec<_>) = bases.into_iter().partition(|salvaged| salvaged.carried);
        let paths = |bases: Vec<contextos_records::SalvagedBase>| {
            bases.into_iter().map(|salvaged| salvaged.base.location.path).collect()
        };
        Self {
            carried: paths(carried),
            left: paths(left),
            register_unreadable: false,
        }
    }
}
