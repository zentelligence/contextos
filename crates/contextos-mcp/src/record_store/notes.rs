//! The notes generated from records, for a base whose secondary store is notes.
//!
//! The database write is the change; the note follows it, and failing to write one is a warning on a change that
//! stands. What is left to do is read from the database (records ahead of their rows, and rows without records), so
//! work interrupted anywhere is found again. A note is told apart from a file someone else wrote, and from a note
//! that has since been written into, by the hash of what was last written there, never by its times.
//!
//! All of this runs while the vault's write lock is held: after a change, by the call that made it, and once as a
//! server starts, for which the lock is only taken if it is free.

use std::collections::BTreeSet;
use std::sync::{Arc, PoisonError};

use contextos_core::{
    Clock, ContentHash, NoteCustody, OpKind, OperationEvent, OperationWarning, RecordStoreError, VaultPath, VaultRootId,
};
use contextos_fs::{NoteFile, lock_host};
use contextos_records::{Export, Exporting, SqliteRecords, StoredRecord};
use sha2::{Digest, Sha256};

use super::declaration::SqliteBase;
use super::error::RecordIssue;
use super::note::RenderedNote;
use super::{At, VaultRecords};

/// A note that had been written into was kept in the trash and then overwritten or removed.
const EDITED: &str = "records/note-edited";
/// A note that had been written into could not be put in the trash, so it was left as it is.
const KEPT: &str = "records/note-kept";
/// A file at a record's path was not generated from it, so it was left as it is.
const NOT_OURS: &str = "records/note-not-ours";
/// A note could not be written or removed. It is tried again at the next write to its base.
const FAILED: &str = "records/note-failed";

/// Warnings raised while no call was there to report them, with the base each concerns.
pub(super) type Unreported = Vec<(VaultRootId, String, OperationWarning)>;

/// What bringing notes into line did: what to report, and which files it wrote or removed.
#[derive(Debug, Default)]
pub(crate) struct NotesOutcome {
    pub(crate) warnings: Vec<OperationWarning>,
    pub(crate) changed: Vec<VaultPath>,
}

impl NotesOutcome {
    fn warn(&mut self, code: &str, message: String) {
        let warning = OperationWarning {
            code: code.to_owned(),
            message,
        };
        if !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }
}

/// A base a change touched, with the paths the change named among its records.
struct Touched {
    root: VaultRootId,
    base: Arc<SqliteBase>,
    named: BTreeSet<String>,
}

/// One note to look at: its record's base and where it is.
struct NoteAt<'a> {
    root: VaultRootId,
    base: &'a SqliteBase,
    relative: &'a str,
    /// Whether the change being reported named this path.
    named: bool,
}

/// What the database holds about one note's path.
struct Held {
    record: Option<(StoredRecord, RenderedNote)>,
    row: Option<Export>,
}

/// A note that could be looked at: its validated path and what is there.
struct Looked {
    path: VaultPath,
    file: NoteFile,
}

fn hash(bytes: &[u8]) -> ContentHash {
    ContentHash::from(<[u8; 32]>::from(Sha256::digest(bytes)))
}

impl VaultRecords {
    /// Brings the notes of every base the event touched into line with their records.
    pub(crate) fn notes_after(&self, event: &OperationEvent) -> NotesOutcome {
        let mut outcome = NotesOutcome::default();
        let touched = self.touched(event);
        for touched in &touched {
            self.reconcile(touched, &mut outcome);
        }
        self.unreported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(root, base, warning)| {
                let concerned = touched
                    .iter()
                    .any(|touched| touched.root == *root && touched.base.base == *base);
                if concerned && !outcome.warnings.contains(warning) {
                    outcome.warnings.push(warning.clone());
                }
                !concerned
            });
        if event.kind == OpKind::Delete && !touched.is_empty() {
            for path in &event.paths {
                self.files.prune_empty_folders(path);
            }
        }
        outcome
    }

    /// Finishes the notes left to do in every base, as a server does once before it serves. A vault whose write lock
    /// another process holds is passed over, so that nothing waits; its next write to the base does the work.
    pub(crate) fn finish_notes(&self) -> Vec<VaultPath> {
        let mut changed = Vec::new();
        for (index, (state_directory, _)) in self.vaults.iter().enumerate() {
            let Ok(root) = VaultRootId::try_from(index) else {
                continue;
            };
            let bases = match self.every_base(root) {
                Ok(bases) => bases,
                Err(issue) => {
                    tracing::warn!(code = issue.code(), "the bases of a vault could not be read");
                    continue;
                }
            };
            if bases.is_empty() {
                continue;
            }
            let lock = state_directory.join(contextos_fs::HOST_WRITE_LOCK);
            let _guard = match lock_host(&lock, std::time::Duration::ZERO) {
                Ok(guard) => guard,
                Err(error) => {
                    tracing::info!(error = %error, "generated notes are left for the next write to their bases");
                    continue;
                }
            };
            for base in bases {
                let touched = Touched {
                    root,
                    base,
                    named: BTreeSet::new(),
                };
                let mut outcome = NotesOutcome::default();
                self.reconcile(&touched, &mut outcome);
                changed.append(&mut outcome.changed);
                let mut unreported = self.unreported.lock().unwrap_or_else(PoisonError::into_inner);
                for warning in outcome.warnings {
                    tracing::warn!(code = %warning.code, "a generated note needs attention");
                    unreported.push((root, touched.base.base.clone(), warning));
                }
            }
        }
        // Looking for bases here must not stand for the search the first question makes: a base put in the vault
        // between now and then is still to be found.
        self.forget_catalogues();
        changed
    }

    /// What becomes of a file at `path` when the record there is moved or deleted.
    pub(super) fn note_custody(&self, path: &VaultPath) -> Result<NoteCustody, RecordStoreError> {
        let root = path.root_id();
        let relative = path.portable_relative();
        let at = At { root, path: &relative };
        let Some(base) = self.governing(at)? else {
            return Ok(NoteCustody::Follows);
        };
        if self.export_row(root, &base, &relative)?.is_some() {
            return Ok(NoteCustody::Generated);
        }
        if !base.notes {
            return Ok(NoteCustody::Follows);
        }
        // A file holding exactly the record's text has nothing in it to lose, whoever wrote it.
        let same = self.stored(root, &base, &relative)?.is_some_and(|(_, note)| {
            matches!(self.files.inspect_note(path), Ok(NoteFile::Holds(bytes)) if bytes == note.text.as_bytes())
        });
        Ok(if same {
            NoteCustody::Follows
        } else {
            NoteCustody::Foreign
        })
    }

    /// The bases whose records the event's paths are among: a record's own base, or for a folder every base that
    /// keeps records in, above, or below it.
    fn touched(&self, event: &OperationEvent) -> Vec<Touched> {
        let mut touched: Vec<Touched> = Vec::new();
        let mut add = |root: VaultRootId, base: Arc<SqliteBase>, named: Vec<String>| match touched
            .iter_mut()
            .find(|held| held.root == root && held.base.base == base.base)
        {
            Some(held) => held.named.extend(named),
            None => touched.push(Touched {
                root,
                base,
                named: named.into_iter().collect(),
            }),
        };
        for path in &event.paths {
            let root = path.root_id();
            let relative = path.portable_relative();
            let at = At { root, path: &relative };
            // A base that cannot be served refused the change itself, so there is nothing of its own to follow.
            if let Ok(Some(base)) = self.governing(at) {
                add(root, base, vec![relative]);
                continue;
            }
            let Ok(declared) = self.declared_bases(root) else {
                continue;
            };
            for (folder, base) in declared {
                let (Some(folder), Ok(base)) = (folder, base) else {
                    continue;
                };
                let within = folder.covers(&relative);
                let above = folder
                    .path
                    .strip_prefix(&relative)
                    .is_some_and(|rest| rest.starts_with('/'));
                if !within && !above {
                    continue;
                }
                // Only a folder moved or deleted changes what is at the paths below it.
                let named = if matches!(event.kind, OpKind::Move | OpKind::Delete) {
                    self.with_database(root, &base, |records| {
                        Ok(records
                            .map(|records| records.paths_below(&relative))
                            .transpose()?
                            .unwrap_or_default())
                    })
                    .unwrap_or_default()
                } else {
                    Vec::new()
                };
                add(root, base, named);
            }
        }
        touched
    }

    /// Deals with the notes a base has still to do, and with those the change named.
    fn reconcile(&self, touched: &Touched, outcome: &mut NotesOutcome) {
        let base = &touched.base;
        let exporting = if base.notes {
            Exporting::Every
        } else {
            Exporting::Removals
        };
        let pending = self.with_database(touched.root, base, |records| {
            Ok(records
                .map(|records| records.pending_exports(exporting))
                .transpose()?
                .unwrap_or_default())
        });
        let pending = match pending {
            Ok(pending) => pending,
            // Its records are still notes of their own.
            Err(RecordIssue::ImportRequired { .. }) => return,
            Err(issue) => {
                outcome.warn(
                    FAILED,
                    format!(
                        "the notes of {} could not be brought into line: {}",
                        base.base,
                        issue.code()
                    ),
                );
                return;
            }
        };
        let paths: BTreeSet<&String> = pending.iter().chain(&touched.named).collect();
        let mut writes = Vec::new();
        for relative in paths {
            let note = NoteAt {
                root: touched.root,
                base,
                relative,
                named: touched.named.contains(relative),
            };
            match self.held(&note) {
                // Still stored, but a narrower base or a change of folder has taken the path: not this base's to show.
                Ok(Held { record: Some(_), .. }) if !self.owns(&note) => {}
                Ok(Held { record: None, row }) => self.remove_note(&note, row.as_ref(), outcome),
                Ok(held) => writes.push((note, held)),
                Err(issue) => outcome.warn(FAILED, failed(relative, issue.code())),
            }
        }
        // Every removal first, so that where names differ only in case the file left behind is gone before the new
        // one is written.
        for (note, held) in writes {
            if base.notes {
                self.write_note(&note, held, outcome);
            }
        }
    }

    fn owns(&self, note: &NoteAt<'_>) -> bool {
        let at = At {
            root: note.root,
            path: note.relative,
        };
        matches!(self.governing(at), Ok(Some(owner)) if owner.base == note.base.base)
    }

    fn held(&self, note: &NoteAt<'_>) -> Result<Held, RecordIssue> {
        Ok(Held {
            record: self.stored(note.root, note.base, note.relative)?,
            row: self.export_row(note.root, note.base, note.relative)?,
        })
    }

    fn export_row(&self, root: VaultRootId, base: &SqliteBase, path: &str) -> Result<Option<Export>, RecordIssue> {
        self.with_database(root, base, |records| {
            Ok(records.map(|records| records.export(path)).transpose()?.flatten())
        })
    }

    fn with_rows(
        &self,
        note: &NoteAt<'_>,
        operation: impl FnOnce(&mut SqliteRecords) -> Result<(), contextos_records::RecordsError>,
        outcome: &mut NotesOutcome,
    ) {
        let done = self.with_database(note.root, note.base, |records| Ok(records.map_or(Ok(()), operation)?));
        if let Err(issue) = done {
            outcome.warn(FAILED, failed(note.relative, issue.code()));
        }
    }

    /// Looks at the file at a note's path, or reports why it cannot be.
    fn look(&self, note: &NoteAt<'_>, outcome: &mut NotesOutcome) -> Option<Looked> {
        // A path that resolves to another has a link in it, which a note is never written through.
        let path = self
            .vault(note.root)
            .and_then(|(vault, _)| vault.path(note.relative))
            .filter(|path| path.portable_relative() == note.relative);
        let Some(path) = path else {
            outcome.warn(FAILED, failed(note.relative, "its path leads through a link or a file"));
            return None;
        };
        match self.files.inspect_note(&path) {
            Ok(file) => Some(Looked { path, file }),
            Err(error) => {
                outcome.warn(FAILED, failed(note.relative, error.code()));
                None
            }
        }
    }

    /// Writes the note of a record, unless what is there is someone else's.
    fn write_note(&self, note: &NoteAt<'_>, held: Held, outcome: &mut NotesOutcome) {
        let Some((stored, rendered)) = held.record else {
            return;
        };
        let Some(Looked { path, file }) = self.look(note, outcome) else {
            return;
        };
        let export = Export {
            revision: stored.revision,
            hash: rendered.content_hash,
            exported: self.clock.now(),
        };
        let mut edited = false;
        let found = match &file {
            NoteFile::Holds(bytes) => Some(hash(bytes)),
            NoteFile::Missing | NoteFile::Obstructed => None,
        };
        let write = match file {
            NoteFile::Obstructed => {
                outcome.warn(FAILED, failed(note.relative, "something other than a file is there"));
                return;
            }
            NoteFile::Missing => true,
            NoteFile::Holds(bytes) if hash(&bytes) == export.hash => false,
            NoteFile::Holds(bytes) => match &held.row {
                None => {
                    outcome.warn(NOT_OURS, not_ours(note.relative));
                    return;
                }
                Some(row) if hash(&bytes) == row.hash => true,
                Some(_) => {
                    if !self.keep(note, &path, &bytes, outcome) {
                        return;
                    }
                    edited = true;
                    true
                }
            },
        };
        let current = held
            .row
            .is_some_and(|row| row.revision == export.revision && row.hash == export.hash);
        if write {
            if let Err(error) = self.files.write_note(&path, rendered.text.as_bytes(), found.as_ref()) {
                outcome.warn(FAILED, failed(note.relative, error.code()));
                return;
            }
        } else if current {
            return;
        }
        if edited {
            outcome.warn(
                EDITED,
                format!(
                    "the note at {} had been edited directly; that text was sent to the trash and the note written \
                     again from its record",
                    note.relative
                ),
            );
        }
        self.with_rows(note, |records| records.record_export(note.relative, &export), outcome);
        outcome.changed.push(path);
    }

    /// Removes the note of a record that is gone.
    fn remove_note(&self, note: &NoteAt<'_>, row: Option<&Export>, outcome: &mut NotesOutcome) {
        let forget = |records: &mut SqliteRecords| records.forget_export(note.relative);
        // A path another base has since taken for a record of its own is that base's to write.
        let taken = |path: &str| {
            let at = At { root: note.root, path };
            matches!(self.governing(at), Ok(Some(other))
                if other.base != note.base.base && matches!(self.stored(note.root, &other, path), Ok(Some(_))))
        };
        if taken(note.relative) {
            self.with_rows(note, forget, outcome);
            return;
        }
        if row.is_none() && !(note.named && note.base.notes) {
            return;
        }
        let Some(Looked { path, file }) = self.look(note, outcome) else {
            return;
        };
        let Some(row) = row else {
            if file != NoteFile::Missing {
                outcome.warn(NOT_OURS, not_ours(note.relative));
            }
            return;
        };
        match file {
            NoteFile::Missing => {}
            NoteFile::Obstructed => outcome.warn(NOT_OURS, not_ours(note.relative)),
            NoteFile::Holds(bytes) => {
                let found = hash(&bytes);
                let edited = found != row.hash;
                if edited && !self.keep(note, &path, &bytes, outcome) {
                    return;
                }
                if let Err(error) = self.files.remove_note(&path, &found) {
                    outcome.warn(FAILED, failed(note.relative, error.code()));
                    return;
                }
                if edited {
                    outcome.warn(
                        EDITED,
                        format!(
                            "the note at {} had been edited directly; that text was sent to the trash and the note \
                             removed with its record",
                            note.relative
                        ),
                    );
                }
                outcome.changed.push(path);
            }
        }
        self.with_rows(note, forget, outcome);
    }

    /// Puts the text written into a note in the trash, reporting whether it is safe to go on.
    fn keep(&self, note: &NoteAt<'_>, path: &VaultPath, bytes: &[u8], outcome: &mut NotesOutcome) -> bool {
        match self.files.trash_copy(path, bytes) {
            Ok(()) => true,
            Err(error) => {
                outcome.warn(
                    KEPT,
                    format!(
                        "the note at {} had been edited directly and that text could not be sent to the trash ({}), \
                         so the note was left as it is",
                        note.relative,
                        error.code()
                    ),
                );
                false
            }
        }
    }
}

fn failed(path: &str, reason: &str) -> String {
    format!("the note at {path} could not be brought into line with its record: {reason}")
}

fn not_ours(path: &str) -> String {
    format!("the file at {path} was not generated from a record, so it was left as it is")
}
