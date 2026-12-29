//! Making SQLite the primary store of a base whose records are notes. Until it has happened the notes hold the
//! records: they are served as files and nothing writes under them.
//!
//! The database is first a copy of the notes, checked note by note against them; the sidecar then stops calling it
//! one; and last, in one transaction, the database records itself as primary. All of it happens under the vault's
//! write lock. Stopped anywhere before that transaction, the notes are still the records and the whole is done again;
//! after it, the database holds every one of them. The notes are left where they are, each recorded as generated from
//! its record.

use std::collections::BTreeMap;
use std::sync::PoisonError;

use contextos_core::{ContentHash, VaultPath, VaultRootId};
use contextos_records::SqliteRecords;

use super::declaration::SqliteBase;
use super::error::{RecordIssue, Unfit};
use super::identity::Stamp;
use super::scan::Scanned;
use super::{At, VaultRecords};

/// The warning of a base that could not be promoted.
const IMPORT_INCOMPLETE: &str = "records/import-incomplete";

impl VaultRecords {
    /// Promotes the base if its database is not yet primary. The caller holds the vault's write lock.
    ///
    /// # Errors
    ///
    /// Refuses a base with a note its database cannot hold, naming the notes, and otherwise returns why the database
    /// cannot be used.
    pub(super) fn settle(&self, root: VaultRootId, base: &SqliteBase) -> Result<(), RecordIssue> {
        match self.with_database(root, base, |_| Ok(())) {
            Err(RecordIssue::ImportIncomplete { .. }) => self.promote(root, base),
            settled => settled,
        }
    }

    /// As [`Self::settle`], for the base at `base`, when it keeps its records in SQLite.
    pub(crate) fn settle_base(&self, base: &VaultPath) -> Result<(), RecordIssue> {
        let relative = base.portable_relative();
        let root = base.root_id();
        match self.sqlite_at(root, &relative)? {
            Some(sqlite) => self.settle(root, &sqlite),
            None => Ok(()),
        }
    }

    /// Settles every base a change at `path` would write under: the one whose record it is, and for a folder every
    /// base that keeps records in, above, or below it.
    pub(super) fn settle_around(&self, path: &VaultPath) -> Result<(), RecordIssue> {
        let root = path.root_id();
        let relative = path.portable_relative();
        if let Some(base) = self.governing(At { root, path: &relative })? {
            return self.settle(root, &base);
        }
        let on_disk: &std::path::Path = path.into();
        if !on_disk.is_dir() {
            return Ok(());
        }
        for (folder, base) in self.declared_bases(root)? {
            let (Some(folder), Ok(base)) = (folder, base) else {
                continue;
            };
            let below = folder
                .path
                .strip_prefix(&relative)
                .is_some_and(|rest| rest.starts_with('/'));
            if below || folder.covers(&relative) {
                self.settle(root, &base)?;
            }
        }
        Ok(())
    }

    /// Refuses a base whose database could not yet be made primary, naming the notes in the way, without writing
    /// anything.
    pub(super) fn assess(&self, root: VaultRootId, base: &SqliteBase) -> Result<(), RecordIssue> {
        let Scanned { unfit, .. } = self.scan(root, base)?;
        if unfit == Unfit::default() {
            Ok(())
        } else {
            Err(RecordIssue::ImportIncomplete {
                base: base.base.clone(),
                unfit,
            })
        }
    }

    fn promote(&self, root: VaultRootId, base: &SqliteBase) -> Result<(), RecordIssue> {
        // Two bases in one folder cannot both take its notes.
        self.sole_holder(root, base)?;
        let scanned = self.scan(root, base)?;
        if scanned.unfit != Unfit::default() {
            return Err(RecordIssue::ImportIncomplete {
                base: base.base.clone(),
                unfit: scanned.unfit,
            });
        }
        let (id, mut records) = self.copy_into(root, base, &scanned)?;
        verify(base, &records, &scanned)?;
        let (vault, _) = self.vault(root).ok_or_else(|| RecordIssue::Stamp {
            base: base.base.clone(),
        })?;
        // Before the switch: a database gone after it must never be taken for a copy that may be built again.
        self.stamp(
            vault,
            Stamp {
                base,
                id: &id,
                copy: false,
            },
        )?;
        records.promote()?;
        // A refusal held for the next write to the base no longer holds.
        self.unreported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(held_root, held_base, warning)| {
                *held_root != root || *held_base != base.base || warning.code != IMPORT_INCOMPLETE
            });
        tracing::info!("a base's records are now kept in its database");
        Ok(())
    }
}

/// Refuses the switch unless the database holds every note's record, each with the fields and body its note has, and
/// nothing else.
pub(super) fn verify(base: &SqliteBase, records: &SqliteRecords, scanned: &Scanned) -> Result<(), RecordIssue> {
    let mut copies: BTreeMap<String, Option<ContentHash>> = records.copies()?;
    let mut unfit = Vec::new();
    for note in &scanned.fit {
        let path = &note.record.path;
        let held = copies.remove(path).flatten().as_ref() == Some(&note.source) && {
            let stored = records.get(path)?.record;
            stored.path == *path && stored.frontmatter == note.record.frontmatter && stored.body == note.record.body
        };
        if !held {
            unfit.push((
                path.clone(),
                "the database does not hold it as it is written".to_owned(),
            ));
        }
    }
    unfit.extend(
        copies
            .into_keys()
            .map(|path| (path, "the database holds a record with no note".to_owned())),
    );
    if unfit.is_empty() {
        Ok(())
    } else {
        Err(RecordIssue::ImportIncomplete {
            base: base.base.clone(),
            unfit: Unfit(unfit),
        })
    }
}
