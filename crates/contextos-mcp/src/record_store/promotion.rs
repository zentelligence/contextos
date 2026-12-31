//! Making SQLite the primary store of a base whose records are notes. Until it has happened the notes hold the
//! records: they are served as files and nothing writes under them.
//!
//! The database is first a copy of the notes, checked note by note against them; the sidecar then stops calling it
//! one; and last, in one transaction, the database records itself as primary. All of it happens under the vault's
//! write lock. Stopped anywhere before that transaction, the notes are still the records and the whole is done again;
//! after it, the database holds every one of them. The notes are left where they are, each recorded as generated from
//! its record.

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError};

use contextos_core::{ContentHash, VaultPath, VaultRootId};
use contextos_records::{BaseRecords, BaseRole, Record};

use super::declaration::{Folder, SqliteBase};
use super::discovery::unpaired_notes;
use super::error::{RecordIssue, Unfit};
use super::scan::Scanned;
use super::{At, VaultRecords};

/// The warning of a base that could not be promoted.
const IMPORT_INCOMPLETE: &str = "records/import-incomplete";

impl VaultRecords {
    /// Promotes the base if its database is not yet primary, returning it as it then stands. The caller holds the
    /// vault's write lock.
    ///
    /// # Errors
    ///
    /// Refuses a base with a note its database cannot hold, naming the notes, and otherwise returns why the database
    /// cannot be used.
    pub(super) fn settle(&self, root: VaultRootId, base: &SqliteBase) -> Result<Arc<SqliteBase>, RecordIssue> {
        match self.with_database(root, base, |_| Ok(())) {
            Err(RecordIssue::ImportIncomplete { .. }) => self.promote(root, base),
            settled => settled.map(|()| Arc::new(base.clone())),
        }
    }

    /// As [`Self::settle`], for the base at `base`, when it keeps its records in SQLite.
    pub(crate) fn settle_base(&self, base: &VaultPath) -> Result<(), RecordIssue> {
        let relative = base.portable_relative();
        let root = base.root_id();
        match self.sqlite_at(root, &relative)? {
            Some(sqlite) => self.settle(root, &sqlite).map(drop),
            None => Ok(()),
        }
    }

    /// Settles every base a change at `path` would write under: the one whose record it is, and for a folder every
    /// base that keeps records in, above, or below it.
    pub(super) fn settle_around(&self, path: &VaultPath) -> Result<(), RecordIssue> {
        let root = path.root_id();
        let relative = path.portable_relative();
        if let Some(base) = self.governing(At { root, path: &relative })? {
            return self.settle(root, &base).map(drop);
        }
        let on_disk: &std::path::Path = path.into();
        if !on_disk.is_dir() {
            return Ok(());
        }
        for (_, folder, base) in self.declared_bases(root)? {
            match base {
                Ok(base) => {
                    if folder.is_some_and(|folder| reaches(&folder, &relative)) {
                        self.settle(root, &base)?;
                    }
                }
                // The records of a base that cannot be served stay behind whatever takes their notes.
                Err(issue) => {
                    if may_hold_below(folder.as_ref(), on_disk, &relative) {
                        return Err(RecordIssue::Held(issue));
                    }
                }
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

    fn promote(&self, root: VaultRootId, base: &SqliteBase) -> Result<Arc<SqliteBase>, RecordIssue> {
        // Two bases in one folder cannot both take its notes.
        self.sole_holder(root, &base.base, &base.folder)?;
        let scanned = self.scan(root, base)?;
        if scanned.unfit != Unfit::default() {
            return Err(RecordIssue::ImportIncomplete {
                base: base.base.clone(),
                unfit: scanned.unfit,
            });
        }
        let base = self.copy_base(root, base)?;
        // Before the switch: a database gone after it is then known to have held this base's records.
        self.name_in_sidecar(root, &base)?;
        self.copy_records(root, &base, |records| {
            self.fill(records, &base, &scanned, |records, changes| {
                records.promote(changes, |records| verify(&base, records, &scanned))
            })
        })?;
        // A refusal held for the next write to the base no longer holds.
        self.unreported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(held_root, held_base, warning)| {
                *held_root != root || *held_base != base.base || warning.code != IMPORT_INCOMPLETE
            });
        tracing::info!("a base's records are now kept in its database");
        let mut promoted = Arc::unwrap_or_clone(base);
        if let Some(row) = &mut promoted.row {
            row.role = BaseRole::Primary;
        }
        Ok(Arc::new(promoted))
    }
}

/// Whether the records of a base that cannot be served may be at or below the folder at `relative`. When neither its
/// definition nor the register names a folder, any folder with notes in it may be the one, and a folder without any
/// holds no record's note to take.
fn may_hold_below(folder: Option<&Folder>, on_disk: &std::path::Path, relative: &str) -> bool {
    match folder {
        Some(folder) => reaches(folder, relative),
        None => unpaired_notes(on_disk).iter().any(|note| {
            std::path::Path::new(note)
                .file_name()
                .is_none_or(|name| name != "index.md")
        }),
    }
}

/// Whether `folder` is at or below `relative`, or a folder whose files are its records.
fn reaches(folder: &Folder, relative: &str) -> bool {
    let below = folder
        .path
        .strip_prefix(relative)
        .is_some_and(|rest| rest.starts_with('/'));
    below || folder.covers(relative)
}

/// Refuses the switch unless the database holds every note's record, each with the fields and body its note has, and
/// nothing else.
pub(super) fn verify(base: &SqliteBase, records: &BaseRecords<'_>, scanned: &Scanned) -> Result<(), RecordIssue> {
    let mut copies: BTreeMap<String, Option<ContentHash>> = records.copies()?;
    // Read by one statement, rather than one for each note.
    let stored: BTreeMap<String, Record> = records
        .records_under(&base.folder.path, true)?
        .into_iter()
        .map(|stored| (stored.record.path.clone(), stored.record))
        .collect();
    let mut unfit = Vec::new();
    for note in &scanned.fit {
        let path = &note.record.path;
        let held = copies.remove(path).flatten().as_ref() == Some(&note.source)
            && stored
                .get(path)
                .is_some_and(|stored| stored.frontmatter == note.record.frontmatter && stored.body == note.record.body);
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
