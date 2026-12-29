//! The copy of a base's notes kept in SQLite. The notes stay the only truth: the copy follows them, a failure to keep
//! it is a warning on a change that stands, and it can always be built again.

use std::collections::{BTreeSet, hash_map::Entry};
use std::sync::PoisonError;

use contextos_core::{Clock, VaultRootId};
use contextos_records::{
    CopyChanges, DatabaseId, DatabaseRole, NewDatabase, NoteCopy, Owner, RecordDatabase, RecordsError, SqliteRecords,
    database_summary, unmark,
};

use super::VaultRecords;
use super::declaration::{CopyBase, SqliteBase};
use super::error::{NAMED_UNFIT, RecordIssue};
use super::identity::{Stamp, holds};
use super::notes::NotesOutcome;
use super::scan::Scanned;

/// A note could not be copied into its base's database, and was left as it is.
const UNFIT: &str = "records/note-unfit";
/// The database could not be brought up to date with the notes. It is tried again at the next write to the base.
const FAILED: &str = "records/copy-failed";

/// A base of notes that keeps a copy, and whether another base holds the database it names.
pub(super) struct Copying<'a> {
    pub(super) base: &'a str,
    pub(super) copy: &'a CopyBase,
    pub(super) shared: bool,
}

impl VaultRecords {
    /// Brings the copy of a base up to date and names it in the sidecar, reporting each note that could not be copied
    /// once, and again whenever a change names it. The caller holds the vault's write lock.
    pub(super) fn keep_copy(
        &self,
        root: VaultRootId,
        copying: &Copying<'_>,
        named: &BTreeSet<String>,
        outcome: &mut NotesOutcome,
    ) {
        let name = copying.base;
        let kept = match copying.copy {
            _ if copying.shared => {
                let issue = RecordIssue::DatabaseShared { base: name.to_owned() };
                Err(format!("{}: {issue}", issue.code()))
            }
            Err(issue) => Err(format!("{}: {issue}", issue.code())),
            Ok(base) => self
                .copy(root, base)
                .map_err(|issue| format!("{}: {issue}", issue.code())),
        };
        let unfit = match kept {
            Ok(unfit) => unfit,
            Err(reason) => {
                outcome.warn(
                    FAILED,
                    format!("the database copy of {name} could not be brought up to date: {reason}"),
                );
                return;
            }
        };
        let fresh: Vec<&(String, String)> = {
            let mut reported = self.reported.lock().unwrap_or_else(PoisonError::into_inner);
            let current: BTreeSet<(String, String)> = unfit.iter().cloned().collect();
            let earlier = match reported.entry((root, name.to_owned())) {
                Entry::Occupied(mut held) => std::mem::replace(held.get_mut(), current),
                Entry::Vacant(empty) => {
                    empty.insert(current);
                    BTreeSet::new()
                }
            };
            unfit
                .iter()
                .filter(|note| named.contains(&note.0) || !earlier.contains(*note))
                .collect()
        };
        for (path, reason) in fresh.iter().take(NAMED_UNFIT) {
            outcome.warn(
                UNFIT,
                format!("the note at {path} is not copied into the database of {name}: {reason}"),
            );
        }
        if let (Some(more @ 1..), Some((path, _))) = (fresh.len().checked_sub(NAMED_UNFIT), fresh.first()) {
            outcome.warn(
                UNFIT,
                format!("{more} more notes of {name} are not copied into its database, besides {path}"),
            );
        }
    }

    /// Copies the base's notes, returning those that could not be.
    fn copy(&self, root: VaultRootId, base: &SqliteBase) -> Result<Vec<(String, String)>, RecordIssue> {
        let scanned = self.scan(root, base)?;
        let (id, _) = self.copy_into(root, base, &scanned)?;
        let (vault, _) = self.vault(root).ok_or_else(|| RecordIssue::Stamp {
            base: base.base.clone(),
        })?;
        // Confirmed still a copy, so a marker left by a promotion that stopped short must not outlast it.
        unmark(vault.state_directory, &id)?;
        self.stamp(
            vault,
            Stamp {
                base,
                id: &id,
                copy: true,
            },
        )?;
        Ok(scanned.unfit.0)
    }

    /// Makes the base's secondary database hold exactly the fit notes, creating or replacing it as needed, with every
    /// count at least the sidecar's and the highest key copied. A primary database is never touched.
    pub(super) fn copy_into(
        &self,
        root: VaultRootId,
        base: &SqliteBase,
        scanned: &Scanned,
    ) -> Result<(DatabaseId, SqliteRecords), RecordIssue> {
        let (vault, _) = self.vault(root).ok_or_else(|| RecordIssue::Stamp {
            base: base.base.clone(),
        })?;
        let held = match &base.id {
            Some(id) => Some(id.clone()),
            None => self.adoptable(root, &base.base)?,
        };
        let summary = match &held {
            Some(id) => database_summary(vault.state_directory, id)?,
            None => None,
        };
        let id = held.unwrap_or_else(|| {
            DatabaseId::from(NewDatabase {
                base: &base.base,
                at: self.clock.now(),
            })
        });
        let database = RecordDatabase {
            state_directory: vault.state_directory.to_path_buf(),
            id: id.clone(),
            owner: Owner::from(base),
            columns: base.columns.clone(),
            role: DatabaseRole::Secondary,
        };
        let mut records = match summary {
            None => SqliteRecords::create(database)?,
            Some(summary) if summary.role == DatabaseRole::Primary => {
                return Err(RecordIssue::PrimaryChanged {
                    base: base.base.clone(),
                });
            }
            Some(summary) if summary.owner.base != base.base && holds(vault, &summary.owner.base, &id) => {
                return Err(RecordIssue::DatabaseShared {
                    base: base.base.clone(),
                });
            }
            Some(_) => match SqliteRecords::open(database.clone()) {
                Err(RecordsError::ColumnChanged { .. }) => SqliteRecords::replace(database)?,
                opened => opened?,
            },
        };
        self.fill(&mut records, base, scanned)?;
        Ok((id, records))
    }

    /// Makes `records` hold exactly the fit notes, with every count at least the sidecar's and the highest key copied.
    pub(super) fn fill(
        &self,
        records: &mut SqliteRecords,
        base: &SqliteBase,
        scanned: &Scanned,
    ) -> Result<(), RecordIssue> {
        records.claim(&Owner::from(base))?;
        let copies = records.copies()?;
        let unchanged: BTreeSet<&str> = scanned
            .fit
            .iter()
            .filter(|note| copies.get(&note.record.path).and_then(Option::as_ref) == Some(&note.source))
            .map(|note| note.record.path.as_str())
            .collect();
        let stale: Vec<String> = copies
            .keys()
            .filter(|path| !unchanged.contains(path.as_str()))
            .cloned()
            .collect();
        let notes: Vec<NoteCopy<'_>> = scanned
            .fit
            .iter()
            .filter(|note| !unchanged.contains(note.record.path.as_str()))
            .map(|note| NoteCopy {
                record: &note.record,
                source: &note.source,
                created: note.created,
                modified: note.modified,
                copied: self.clock.now(),
            })
            .collect();
        records.apply_copies(CopyChanges {
            stale: &stale,
            notes: &notes,
            counts: &base.numbers,
        })?;
        Ok(())
    }
}
