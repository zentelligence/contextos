//! What may be done to a base of records' own two files. The sidecar holds the id of the base, so it goes where the
//! `.base` file goes; and neither is taken away while the database holds records that only they lead to. Bases of
//! notes are not looked at beyond their sidecar, and keep every file operation they had.

use std::path::Path;

use contextos_core::{DeleteMode, DeleteMutation, MoveMutation, RecordStoreError, VaultPath, VaultRootId};
use contextos_records::{BaseRole, RecordsError, RegisteredBase};

use super::VaultRecords;
use super::catalogue::Concern;
use super::declaration::{Declaration, DeclaringVault, HeldId, SidecarFacts, sidecar_of};
use super::discovery::{discover, unpaired_notes};
use super::error::RecordIssue;
use super::ownership::{Register, Unusable};

/// The files moved or deleted: the request's path, its vault, and what it names.
struct Target<'a> {
    root: VaultRootId,
    vault: DeclaringVault<'a>,
    relative: String,
}

impl VaultRecords {
    /// As the record store port's `check_move`.
    pub(super) fn companion_of(
        &self,
        request: &MoveMutation,
    ) -> Result<Option<(VaultPath, VaultPath)>, RecordStoreError> {
        let Some(source) = self.target(&request.source) else {
            return Ok(None);
        };
        let to = request.destination.portable_relative();
        let same_vault = request.destination.root_id() == source.root;
        let kept = same_vault && !to.split('/').any(|name| name.starts_with('.'));
        let on_disk: &Path = (&request.source).into();
        if on_disk.is_dir() {
            for below in discover(on_disk) {
                let base = format!("{}/{below}", source.relative);
                self.check_carried(&source, &base, kept)?;
                self.check_followers(source.root, &base)?;
            }
            return Ok(None);
        }
        if !on_disk.is_file() {
            return Ok(None);
        }
        let from = &source.relative;
        if has_extension(from, "base") {
            self.check_named(source.root, from)?;
            if same_vault && has_extension(&to, "base") {
                self.check_followers(source.root, from)?;
            }
            let sidecar = sidecar_of(from);
            if !source
                .vault
                .sidecar_facts(&sidecar)
                .is_some_and(|facts| facts.is_sqlite())
            {
                return Ok(None);
            }
            let unsupported = || RecordIssue::BaseMoveUnsupported { path: from.clone() };
            if !kept || !has_extension(&to, "base") {
                return Err(unsupported().into());
            }
            let companion = source
                .vault
                .path(&sidecar)
                .zip(source.vault.path(&sidecar_of(&to)))
                .ok_or_else(unsupported)?;
            return Ok(Some(companion));
        }
        if has_extension(from, "md") {
            let refused = || RecordIssue::SidecarMoveUnsupported { path: from.clone() };
            let root = source.vault.root.path();
            if root.join(from).with_extension("base").is_file() {
                if source.vault.sidecar_facts(from).is_some_and(|facts| facts.is_sqlite()) {
                    return Err(refused().into());
                }
            } else if self.stranded_row(&source, from)?.is_some() {
                // Back beside a base that has no sidecar is the one way a stranded sidecar may go.
                let reunites =
                    same_vault && has_extension(&to, "md") && root.join(&to).with_extension("base").is_file();
                if !reunites {
                    return Err(refused().into());
                }
            }
        }
        Ok(None)
    }

    /// As the record store port's `check_delete`.
    pub(super) fn check_removal(&self, request: &DeleteMutation) -> Result<(), RecordStoreError> {
        let Some(target) = self.target(&request.path) else {
            return Ok(());
        };
        let on_disk: &Path = (&request.path).into();
        if on_disk.is_dir() {
            // Only a recursive delete takes a folder's files with it.
            if request.mode == DeleteMode::HardRecursive {
                let below = |path: String| format!("{}/{path}", target.relative);
                for base in discover(on_disk) {
                    self.check_base_removal(&target, &below(base))?;
                }
                for note in unpaired_notes(on_disk) {
                    self.check_stranded_removal(&target, &below(note))?;
                }
            }
            return Ok(());
        }
        let path = &target.relative;
        if has_extension(path, "base") && on_disk.is_file() {
            self.check_base_removal(&target, path)?;
        } else if has_extension(path, "md") && on_disk.is_file() {
            if target.vault.root.path().join(path).with_extension("base").is_file() {
                if target.vault.sidecar_facts(path).is_some_and(|facts| facts.is_sqlite()) {
                    return Err(RecordIssue::SidecarDeleteUnsupported { path: path.clone() }.into());
                }
            } else {
                self.check_stranded_removal(&target, path)?;
            }
        }
        Ok(())
    }

    fn target(&self, path: &VaultPath) -> Option<Target<'_>> {
        let root = path.root_id();
        let (vault, _) = self.vault(root)?;
        Some(Target {
            root,
            vault,
            relative: path.portable_relative(),
        })
    }

    /// Refuses a base that the database holds the records of while its sidecar does not say so: its path may be all
    /// that leads to them.
    fn check_named(&self, root: VaultRootId, base: &str) -> Result<(), RecordIssue> {
        let (_, mut catalogue) = self.catalogue(root)?;
        catalogue.watch(base);
        drop(catalogue);
        let (_, catalogue) = self.refreshed(root, Concern::Path(base))?;
        match catalogue.declared(base).map(|declared| &declared.declaration) {
            Some(Declaration::Unusable(issue)) if matches!(issue.as_ref(), RecordIssue::PrimaryChanged { .. }) => {
                Err(RecordIssue::Held(issue.clone()))
            }
            _ => Ok(()),
        }
    }

    /// Refuses to carry the base at `base` along inside a folder, when that would lose track of it or of its records.
    fn check_carried(&self, source: &Target<'_>, base: &str, kept: bool) -> Result<(), RecordIssue> {
        self.check_named(source.root, base)?;
        if !source
            .vault
            .sidecar_facts(&sidecar_of(base))
            .is_some_and(|facts| facts.is_sqlite())
        {
            return Ok(());
        }
        let unsupported = || RecordIssue::BaseMoveUnsupported {
            path: source.relative.clone(),
        };
        if !kept {
            return Err(unsupported());
        }
        let (register, catalogue) = self.judged(source.root, Concern::Path(base))?;
        let (declaration, row) = catalogue.declared(base).map_or((None, None), |declared| {
            (Some(declared.declaration.clone()), declared.row.clone())
        });
        drop(catalogue);
        let below = format!("{}/", source.relative);
        let holds_records_below = match declaration {
            Some(Declaration::Sqlite(sqlite)) => self
                .entries_of(source.root, &sqlite)?
                .iter()
                .any(|entry| entry.path.starts_with(&below)),
            // Where its records are cannot be told.
            Some(Declaration::Unusable(_)) => row.is_some_and(|row| {
                row_of(&register, row.id.as_ref()).is_some_and(|row| self.holds_records(source.root, &row.id))
            }),
            _ => false,
        };
        if holds_records_below {
            return Err(unsupported());
        }
        Ok(())
    }

    /// Refuses to delete the `.base` file of a base whose database holds records, unless it is only a copy.
    fn check_base_removal(&self, target: &Target<'_>, base: &str) -> Result<(), RecordIssue> {
        self.check_named(target.root, base)?;
        let Some(facts) = target
            .vault
            .sidecar_facts(&sidecar_of(base))
            .filter(SidecarFacts::is_sqlite)
        else {
            return Ok(());
        };
        match &facts {
            SidecarFacts::Read {
                id: HeldId::Invalid, ..
            } => return Err(RecordIssue::InvalidBaseId { base: base.to_owned() }),
            SidecarFacts::Unreadable { .. } => {
                return Err(RecordIssue::UnreadableDeclaration { base: base.to_owned() });
            }
            SidecarFacts::Read { .. } => {}
        }
        let (register, catalogue) = self.judged(target.root, Concern::Every)?;
        let declared = catalogue.declared(base);
        if declared.is_some_and(|declared| declared.copy) {
            return Ok(());
        }
        match &register {
            Register::Unusable(why) => Err(why.refusing(base)),
            Register::Absent if facts.names_a_base() => Err(Unusable::Database(RecordsError::Missing).refusing(base)),
            Register::Absent => Ok(()),
            Register::Rows(_) => {
                let row = declared.and_then(|declared| declared.row.as_ref());
                let Some(row) = row else {
                    // Its records may be in a database that no longer has this base.
                    return match facts.id() {
                        Some(id) => {
                            Err(Unusable::Database(RecordsError::BaseMissing { base_id: id.clone() }).refusing(base))
                        }
                        None => Ok(()),
                    };
                };
                if row.role == BaseRole::Primary
                    && row_of(&register, row.id.as_ref()).is_some_and(|row| self.holds_records(target.root, &row.id))
                {
                    Err(RecordIssue::BaseHoldsRecords { base: base.to_owned() })
                } else {
                    Ok(())
                }
            }
        }
    }

    /// The row that the note at `note`, which has no `.base` beside it, is the stranded sidecar of.
    fn stranded_row(&self, target: &Target<'_>, note: &str) -> Result<Option<RegisteredBase>, RecordIssue> {
        let Some(id) = target.vault.sidecar_facts(note).and_then(|facts| facts.id().cloned()) else {
            return Ok(None);
        };
        let (register, catalogue) = self.judged(target.root, Concern::Every)?;
        let held = catalogue.bases().any(|(base, _)| {
            target.vault.root.path().join(base).is_file()
                && catalogue
                    .stated(base)
                    .is_some_and(|stated| stated.id.valid() == Some(&id))
        });
        Ok(row_of(&register, id.as_ref())
            .filter(|row| !held && row.role == BaseRole::Primary)
            .cloned())
    }

    /// Refuses to delete a stranded sidecar whose row holds records.
    fn check_stranded_removal(&self, target: &Target<'_>, note: &str) -> Result<(), RecordIssue> {
        if self
            .stranded_row(target, note)?
            .is_some_and(|row| self.holds_records(target.root, &row.id))
        {
            return Err(RecordIssue::SidecarDeleteUnsupported { path: note.to_owned() });
        }
        Ok(())
    }
}

/// The register's row with the id `id`, when it can be read and has one.
fn row_of<'a>(register: &'a Register, id: &str) -> Option<&'a RegisteredBase> {
    match register {
        Register::Rows(rows) => rows.iter().find(|row| row.id.as_ref() == id),
        Register::Absent | Register::Unusable(_) => None,
    }
}

fn has_extension(path: &str, wanted: &str) -> bool {
    Path::new(path).extension().is_some_and(|extension| extension == wanted)
}

#[cfg(test)]
#[path = "base_files_test.rs"]
mod tests;
