//! Rebuilding a lost base from its notes. It is done only when asked for by name: nothing that reads, writes, or
//! starts a server does it, since a database can look lost when the vault folder has only been moved, and a rebuild
//! would then put older copies where good records could be had again.
//!
//! A base a damaged database still gives up whole, the named one included, is carried across as it is: its rows are
//! never older than its notes. Only a base that is not there whole is rebuilt from its notes, which are scanned,
//! copied, verified, and made primary as when a base first moves to SQLite. A base the sound database does not have is
//! added to it in one transaction. A missing or damaged database is replaced by one built apart, holding the named
//! base and every other base a damaged one still gives up, which takes the live name only once whole. So a rebuild
//! stopped anywhere leaves the bases refused as they were. All of it happens under the vault's write lock, and whether
//! the records are lost is judged again there.

use std::path::PathBuf;
use std::sync::{Arc, PoisonError};

use contextos_core::{Clock, VaultPath, VaultRootId};
use contextos_records::{
    BaseId, BaseLocation, BaseRecords, BaseRole, CopyChanges, DatabaseCondition, HostFiles, NewBase, NewBaseId,
    NoteCopy, Rebuild, RecordsError, RegisteredBase, Salvage, SalvagedBase, VaultDatabase, inspect_database,
    survey_damaged,
};
use thiserror::Error;

use super::VaultRecords;
use super::catalogue::Concern;
use super::declaration::{BaseDefinition, SqliteBase, Storage};
use super::error::{RecordIssue, Unfit};
use super::health::Loss;
use super::identity::{Holders, had_records, make_room, vacated};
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

/// Where a rebuild takes the named base's records from.
enum Source {
    /// The damaged database, which still gives up every one of its rows.
    Database,
    Notes(Scanned),
}

/// A rebuild that may be made.
pub(crate) struct Rebuildable {
    pub(crate) loss: Loss,
    /// How many notes it would be made from, or `None` when the base's rows are carried across as they are.
    pub(crate) notes: Option<usize>,
    pub(crate) writes_notes: bool,
    pub(crate) others: Others,
    definition: Arc<BaseDefinition>,
    id: BaseId,
    directory: PathBuf,
    source: Source,
}

/// What a rebuild did.
pub(crate) struct Rebuilt {
    pub(crate) loss: Loss,
    /// Whether the named base's rows were carried across as they were, rather than rebuilt from its notes.
    pub(crate) carried: bool,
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
            _ => {
                let lost = had_records(vault).map_err(|unsearched| RecordIssue::Unsearched {
                    base: name(),
                    unsearched,
                })?;
                if !lost {
                    return Err(not_yet());
                }
                Loss::Missing
            }
        };
        let survey = if loss == Loss::Damaged {
            let salvage = survey_damaged(&directory, |_| true)
                .map_err(RecordIssue::from)
                .map_err(|issue| issue.about(relative))?;
            Some(salvage)
        } else {
            None
        };
        let holders = self.holders(root)?;
        let own = survey
            .as_ref()
            .and_then(|salvage| own_row(salvage, &definition, &holders));
        let id = definition
            .id
            .clone()
            .or_else(|| own.map(|own| own.base.id.clone()))
            .unwrap_or_else(|| {
                BaseId::from(NewBaseId {
                    base: relative,
                    at: self.clock.now(),
                })
            });
        let source = if own.is_some_and(whole) {
            Source::Database
        } else {
            Source::Notes(self.fit_notes(root, &definition)?)
        };
        let others = survey
            .as_ref()
            .map(|salvage| Others::beside(salvage, &id, relative, &holders))
            .unwrap_or_default();
        Ok(Rebuildable {
            loss,
            notes: match &source {
                Source::Database => None,
                Source::Notes(scanned) => Some(scanned.fit.len()),
            },
            writes_notes: definition.notes,
            others,
            definition,
            id,
            directory,
            source,
        })
    }

    /// The notes of a base to be rebuilt from them, every one of which must fit, and at least one there.
    fn fit_notes(&self, root: VaultRootId, definition: &Arc<BaseDefinition>) -> Result<Scanned, RebuildRefusal> {
        let base = definition.base.clone();
        let scanned = self.scan(
            root,
            &SqliteBase {
                definition: Arc::clone(definition),
                row: None,
            },
        )?;
        if scanned.unfit != Unfit::default() {
            return Err(RebuildRefusal::Unfit {
                base,
                unfit: scanned.unfit,
            });
        }
        if scanned.fit.is_empty() {
            return Err(RebuildRefusal::NoNotes { base });
        }
        Ok(scanned)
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
            source,
            mut others,
            ..
        } = self.rebuildable(root, relative)?;
        let (vault, _) = self.vault(root).ok_or_else(|| RebuildRefusal::NotInDatabase {
            base: relative.to_owned(),
        })?;
        let base = SqliteBase { definition, row: None };
        let location = BaseLocation::from(&*base.definition);
        let failed = |error: RecordsError| RecordIssue::from(error).about(relative);
        let holders = self.holders(root)?;
        // Room is made first for the named base, so that whatever is registered at its path is kept elsewhere.
        let put = |database: &mut VaultDatabase| -> Result<(), RecordIssue> {
            make_room(database, &location.path, &id, &holders)?;
            match &source {
                Source::Database => Ok(database.relocate(&id, &location)?),
                Source::Notes(scanned) => self.add(
                    database,
                    &Adding {
                        id: &id,
                        location: &location,
                        base: &base,
                        scanned,
                    },
                ),
            }
        };
        let carried = matches!(source, Source::Database);
        let mut kept = Vec::new();
        let mut held = Vec::new();
        if loss == Loss::Absent {
            self.database(root, relative)?
                .with(super::access(), |database| {
                    let Some((database, _)) = database else {
                        return Err(RecordsError::Missing.into());
                    };
                    put(database)
                })
                .map_err(|issue| issue.about(relative))?;
        } else {
            let mut rebuild = Rebuild::begin(&directory).map_err(failed)?;
            if loss == Loss::Damaged {
                let salvage = rebuild.carry(|row| carried || row.id != id).map_err(failed)?;
                others = Others::beside(&salvage, &id, relative, &holders);
            }
            put(rebuild.database())?;
            if carried {
                held = rebuild.database().record_paths(&id).map_err(failed)?;
            }
            let at = self.clock.now();
            kept = self
                .database(root, relative)?
                .released(|| rebuild.install(&HostFiles, &id, at))
                .map_err(failed)?;
        }
        // What was held to be said of the lost records no longer holds.
        self.unreported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(held_root, held_base, _)| *held_root != root || *held_base != base.base);
        tracing::info!("a base's lost records were rebuilt");
        // A sidecar that lost the id is put right. The records are in place already, so a failure is one to report,
        // and the next write to the base tries again.
        let unstamped = self.stamp(root, relative, &id).err().map(|issue| issue.code());
        if let Source::Notes(scanned) = &source {
            held = scanned.fit.iter().map(|note| note.record.path.clone()).collect();
        }
        let records = held.iter().filter_map(|path| vault.path(path)).collect();
        Ok(Rebuilt {
            loss,
            carried,
            kept,
            others,
            records,
            unstamped,
        })
    }

    /// Adds a base to a database, filled from its notes and verified, as its primary store.
    fn add(&self, database: &mut VaultDatabase, adding: &Adding<'_>) -> Result<(), RecordIssue> {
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
                folder: None,
            },
            |records: &BaseRecords<'_>| verify(base, records, scanned),
        )
    }
}

/// The row of a damaged database that is the named base's own: the one with the id its sidecar holds, or, when it
/// holds none, the one at its path that no other base holds.
pub(super) fn own_row<'a>(
    salvage: &'a Salvage,
    definition: &BaseDefinition,
    holders: &Holders,
) -> Option<&'a SalvagedBase> {
    let Salvage::Bases(bases) = salvage else {
        return None;
    };
    let at_its_path = |row: &RegisteredBase| {
        row.location.path == definition.base
            && holders
                .get(row.id.as_ref())
                .is_none_or(|holder| holder.path == definition.base)
    };
    bases.iter().find(|salvaged| match &definition.id {
        Some(id) => salvaged.base.id == *id,
        None => at_its_path(&salvaged.base),
    })
}

/// Whether a base's records can all be carried across and are the database's own, not a copy of notes.
pub(super) fn whole(salvaged: &SalvagedBase) -> bool {
    salvaged.carried && salvaged.base.role == BaseRole::Primary
}

impl Others {
    /// What `salvage` holds besides the base `named`, each by the path it will be registered at: one at the named
    /// base's path, `relative`, leaves it.
    fn beside(salvage: &Salvage, named: &BaseId, relative: &str, holders: &Holders) -> Self {
        let Salvage::Bases(bases) = salvage else {
            return Self {
                register_unreadable: true,
                ..Self::default()
            };
        };
        let mut others = Self::default();
        for salvaged in bases.iter().filter(|salvaged| salvaged.base.id != *named) {
            let row = &salvaged.base;
            let path = if row.location.path != relative {
                row.location.path.clone()
            } else if holders
                .get(row.id.as_ref())
                .is_some_and(|holder| holder.path != relative)
            {
                vacated(relative, row, holders).path
            } else {
                format!("the records under base_id {}, which no base holds", row.id.as_ref())
            };
            if salvaged.carried {
                others.carried.push(path);
            } else {
                others.left.push(path);
            }
        }
        others
    }
}
