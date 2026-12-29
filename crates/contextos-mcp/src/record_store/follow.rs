//! The work a change or a server's start sets off on a base's database, beyond its notes: keeping the copy of a base
//! of notes, and promoting a base that has come to declare SQLite its primary store. Both run under the vault's write
//! lock.

use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, PoisonError};

use contextos_core::{OperationEvent, VaultPath, VaultRootId};
use contextos_fs::lock_host;
use contextos_records::{DatabaseId, DatabaseRole, unmark};

use super::VaultRecords;
use super::catalogue::Concern;
use super::copy::Copying;
use super::declaration::{CopyBase, Declaration, Folder, SqliteBase, sidecar_of};
use super::error::RecordIssue;
use super::notes::{NotesOutcome, Touched};

/// What a base asks to have done with its database.
enum Work {
    Copy(CopyBase),
    Promote(Arc<SqliteBase>),
    /// Only to see that the database a base of notes names is still no more than a copy.
    Confirm,
}

/// A base with such work, and the files a change to which may bear on it.
struct Stored {
    base: String,
    /// The database that the sidecar of a base of notes names.
    named: Option<DatabaseId>,
    folder: Option<Folder>,
    template: Option<String>,
    shared: bool,
    work: Work,
}

impl Stored {
    /// Whether a change at `path` may bear on the base: its own files, or anything in, above, or below its folder.
    fn concerns(&self, path: &str) -> bool {
        path == self.base
            || path == sidecar_of(&self.base)
            || self.template.as_deref() == Some(path)
            || self.folder.as_ref().is_some_and(|folder| {
                folder.holds(path)
                    || folder.covers(path)
                    || folder.path.strip_prefix(path).is_some_and(|rest| rest.starts_with('/'))
            })
    }
}

impl VaultRecords {
    /// Does the work each base the event concerns asks for, returning those bases.
    pub(super) fn follow(&self, event: &OperationEvent, outcome: &mut NotesOutcome) -> HashSet<(VaultRootId, String)> {
        let mut followed = HashSet::new();
        let roots: HashSet<VaultRootId> = event.paths.iter().map(VaultPath::root_id).collect();
        for root in roots {
            let named: BTreeSet<String> = event
                .paths
                .iter()
                .filter(|path| path.root_id() == root)
                .map(VaultPath::portable_relative)
                .collect();
            for stored in self.stored_bases(root) {
                if named.iter().any(|path| stored.concerns(path)) {
                    self.work(root, &stored, &named, outcome);
                    followed.insert((root, stored.base));
                }
            }
        }
        followed
    }

    /// Finishes what an earlier run left to do in every base, as a server does once before it serves. A vault whose
    /// write lock another process holds is passed over, so that nothing waits; its next write to the base does the
    /// work. Returns the notes written or removed.
    pub(crate) fn finish_notes(&self) -> Vec<VaultPath> {
        let mut changed = Vec::new();
        for (index, (state_directory, _)) in self.vaults.iter().enumerate() {
            let Ok(root) = VaultRootId::try_from(index) else {
                continue;
            };
            if self.stored_bases(root).is_empty() {
                continue;
            }
            let lock = state_directory.join(contextos_fs::HOST_WRITE_LOCK);
            let _guard = match lock_host(&lock, std::time::Duration::ZERO) {
                Ok(guard) => guard,
                Err(error) => {
                    tracing::info!(error = %error, "record databases and generated notes are left for the next write");
                    continue;
                }
            };
            for stored in self.stored_bases(root) {
                let mut outcome = NotesOutcome::default();
                self.work(root, &stored, &BTreeSet::new(), &mut outcome);
                self.hold(root, &stored.base, outcome.warnings);
            }
            let bases = match self.every_base(root) {
                Ok(bases) => bases,
                Err(issue) => {
                    tracing::warn!(code = issue.code(), "the bases of a vault could not be read");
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
                self.hold(root, &touched.base.base, outcome.warnings);
            }
        }
        // Looking for bases here must not stand for the search the first question makes: a base put in the vault
        // between now and then is still to be found.
        self.forget_catalogues();
        changed
    }

    /// Keeps warnings raised with no call to report them for the next write to their base.
    fn hold(&self, root: VaultRootId, base: &str, warnings: Vec<contextos_core::OperationWarning>) {
        let mut unreported = self.unreported.lock().unwrap_or_else(PoisonError::into_inner);
        for warning in warnings {
            tracing::warn!(code = %warning.code, "a base's records need attention");
            unreported.push((root, base.to_owned(), warning));
        }
    }

    /// Removes the marker of the database `id` once it is seen to be no more than a copy.
    fn unmark_copy(&self, root: VaultRootId, id: &DatabaseId) -> Result<(), RecordIssue> {
        let Some((vault, _)) = self.vault(root) else {
            return Ok(());
        };
        if vault
            .summary(id)?
            .is_some_and(|summary| summary.role == DatabaseRole::Secondary)
        {
            unmark(vault.state_directory, id)?;
        }
        Ok(())
    }

    fn stored_bases(&self, root: VaultRootId) -> Vec<Stored> {
        let Ok((vault, mut catalogue)) = self.catalogue(root) else {
            return Vec::new();
        };
        catalogue.refresh(vault, Concern::Every);
        catalogue
            .bases()
            .filter_map(|(path, declared)| {
                let work = match &declared.declaration {
                    Declaration::Copied(copy) => Work::Copy(copy.clone()),
                    Declaration::Sqlite(base) if !declared.copy => Work::Promote(Arc::clone(base)),
                    Declaration::Notes if declared.id.is_some() => Work::Confirm,
                    Declaration::Sqlite(_) | Declaration::Notes | Declaration::Unusable(_) => return None,
                };
                Some(Stored {
                    base: path.to_owned(),
                    named: declared.id.clone().filter(|_| matches!(work, Work::Confirm)),
                    folder: declared.folder.clone(),
                    template: declared.template.clone(),
                    shared: declared.copy,
                    work,
                })
            })
            .collect()
    }

    fn work(&self, root: VaultRootId, stored: &Stored, named: &BTreeSet<String>, outcome: &mut NotesOutcome) {
        match &stored.work {
            Work::Confirm => {
                if let Some(id) = &stored.named
                    && let Err(issue) = self.unmark_copy(root, id)
                {
                    tracing::warn!(code = issue.code(), "the marker of a copy could not be removed");
                }
            }
            Work::Copy(copy) => self.keep_copy(
                root,
                &Copying {
                    base: &stored.base,
                    copy,
                    shared: stored.shared,
                },
                named,
                outcome,
            ),
            Work::Promote(base) => match self.settle(root, base) {
                Ok(()) => {}
                Err(issue @ RecordIssue::ImportIncomplete { .. }) => outcome.warn(issue.code(), issue.to_string()),
                // Its records are served, or refused with this, whenever they are asked for.
                Err(issue) => tracing::warn!(code = issue.code(), "a base could not be settled"),
            },
        }
    }
}
