//! The copy of a base's notes kept in SQLite. The notes stay the only truth: the copy follows them, a failure to keep
//! it is a warning on a change that stands, and it can always be built again.

use std::collections::{BTreeSet, hash_map::Entry};
use std::sync::{Arc, PoisonError};

use contextos_core::{Clock, VaultRootId};
use contextos_records::{BaseLocation, BaseRecords, BaseRole, CopyChanges, NoteCopy, RecordsError};

use super::VaultRecords;
use super::declaration::{CopyBase, SqliteBase};
use super::error::{NAMED_UNFIT, RecordIssue};
use super::notes::NotesOutcome;
use super::scan::Scanned;

/// A note could not be copied into its base's database, and was left as it is.
const UNFIT: &str = "records/note-unfit";
/// The database could not be brought up to date with the notes. It is tried again at the next write to the base.
const FAILED: &str = "records/copy-failed";

/// A base of notes that keeps a copy.
pub(super) struct Copying<'a> {
    pub(super) base: &'a str,
    pub(super) copy: &'a CopyBase,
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
        let base = self.copy_base(root, base)?;
        self.copy_records(root, &base, |records| {
            self.fill(records, &base, &scanned, |records, changes| {
                Ok(records.apply_copies(changes)?)
            })
        })?;
        self.name_in_sidecar(root, &base)?;
        Ok(scanned.unfit.0)
    }

    /// The base registered as a copy, at its present path. A base whose records the database alone holds is never one.
    pub(super) fn copy_base(&self, root: VaultRootId, base: &SqliteBase) -> Result<Arc<SqliteBase>, RecordIssue> {
        let base = self.registered(root, base, BaseRole::Copy)?;
        if base.row.as_ref().is_some_and(|row| row.role == BaseRole::Primary) {
            return Err(RecordIssue::PrimaryChanged {
                base: base.base.clone(),
            });
        }
        self.claim(root, &base)?;
        Ok(base)
    }

    /// Runs `operation` on the records of a copy, emptied first when its template no longer fits what it holds.
    pub(super) fn copy_records<T>(
        &self,
        root: VaultRootId,
        base: &SqliteBase,
        operation: impl FnOnce(&mut BaseRecords<'_>) -> Result<T, RecordIssue>,
    ) -> Result<T, RecordIssue> {
        let row = base.row.as_ref().ok_or_else(|| RecordIssue::Stamp {
            base: base.base.clone(),
        })?;
        self.database(root, &base.base)?
            .with(super::access(), |database| {
                let Some((database, _)) = database else {
                    return Err(RecordsError::Missing.into());
                };
                if let Err(error) = database.records_of(&row.id, &base.columns) {
                    if !matches!(error, RecordsError::ColumnChanged { .. }) {
                        return Err(error.into());
                    }
                    database.reset_copy(&row.id, &base.columns)?;
                }
                operation(&mut database.records_of(&row.id, &base.columns)?)
            })
            .map_err(|issue| issue.about(&base.base))
    }

    /// Hands `apply` the changes that leave the records holding exactly the fit notes, with every count at least the
    /// sidecar's and the highest key copied. A folder the filters have changed to is taken in the same transaction,
    /// since the notes scanned there can only be stored under it.
    pub(super) fn fill<T>(
        &self,
        records: &mut BaseRecords<'_>,
        base: &SqliteBase,
        scanned: &Scanned,
        apply: impl FnOnce(&mut BaseRecords<'_>, CopyChanges<'_>) -> Result<T, RecordIssue>,
    ) -> Result<T, RecordIssue> {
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
        apply(
            records,
            CopyChanges {
                stale: &stale,
                notes: &notes,
                counts: &base.numbers,
                folder: Some(&BaseLocation::from(&*base.definition)),
            },
        )
    }
}

#[cfg(test)]
#[path = "copy_test.rs"]
mod tests;
