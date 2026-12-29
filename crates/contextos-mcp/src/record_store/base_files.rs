//! What may be done to a base of records' own two files. The sidecar holds the id of the database, so it goes where the
//! `.base` file goes; and neither is taken away while the database holds records that only they lead to. Bases of
//! notes are not looked at beyond their sidecar, and keep every file operation they had.

use std::path::Path;

use contextos_core::{DeleteMode, DeleteMutation, MoveMutation, RecordStoreError, VaultPath, VaultRootId};
use contextos_records::{DatabaseId, DatabaseRole, PrimaryMarker, database_ids, database_summary, primaries, unmark};

use super::VaultRecords;
use super::catalogue::Concern;
use super::declaration::{Declaration, DeclaringVault, HeldId, SidecarFacts, sidecar_of};
use super::discovery::{discover, exists_exactly, unpaired_notes};
use super::error::RecordIssue;
use super::identity::holds;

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
            let Some(facts) = source.vault.sidecar_facts(&sidecar).filter(SidecarFacts::is_sqlite) else {
                return Ok(None);
            };
            let unsupported = || RecordIssue::BaseMoveUnsupported { path: from.clone() };
            if !kept || !has_extension(&to, "base") {
                return Err(unsupported().into());
            }
            self.check_stamped(&source, from, &facts)?;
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
            } else if self.stranded_database(&source, from)?.is_some() {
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
                if !database_ids(target.vault.state_directory).is_ok_and(|ids| ids.is_empty()) {
                    for note in unpaired_notes(on_disk) {
                        self.check_stranded_removal(&target, &below(note))?;
                    }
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

    /// As the record store port's `deleted`. A base taken away by a tool with its database emptied has no records
    /// left to guard, so its marker goes, and no longer refuses another base over its folder. Done only once the
    /// `.base` file has gone, so that a delete that fails leaves the marker as it was.
    pub(super) fn retire_markers(&self, request: &DeleteMutation) -> Result<(), RecordIssue> {
        let path = request.path.portable_relative();
        if !(has_extension(&path, "base") || request.mode == DeleteMode::HardRecursive) {
            return Ok(());
        }
        let Some((vault, _)) = self.vault(request.path.root_id()) else {
            return Ok(());
        };
        let folder = format!("{path}/");
        for PrimaryMarker { id, owner } in primaries(vault.state_directory)? {
            let gone = (owner.base == path || owner.base.starts_with(&folder))
                && !exists_exactly(vault.root.path(), &owner.base);
            if !gone {
                continue;
            }
            let emptied = matches!(vault.summary(&id), Ok(Some(summary))
                if summary.role == DatabaseRole::Primary && !summary.holds_records && summary.owner.base == owner.base);
            if emptied {
                unmark(vault.state_directory, &id)?;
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

    /// Refuses a base that a database holds the records of while its sidecar does not say so: its path is all that
    /// leads to them.
    fn check_named(&self, root: VaultRootId, base: &str) -> Result<(), RecordIssue> {
        let (vault, mut catalogue) = self.catalogue(root)?;
        catalogue.watch(base);
        catalogue.refresh(vault, Concern::Path(base));
        catalogue
            .unnamed(base)
            .map_or(Ok(()), |issue| Err(RecordIssue::Held(issue)))
    }

    /// Refuses to carry the base at `base` along inside a folder, when that would lose track of it or of its records.
    fn check_carried(&self, source: &Target<'_>, base: &str, kept: bool) -> Result<(), RecordIssue> {
        self.check_named(source.root, base)?;
        let Some(facts) = source
            .vault
            .sidecar_facts(&sidecar_of(base))
            .filter(SidecarFacts::is_sqlite)
        else {
            return Ok(());
        };
        let unsupported = || RecordIssue::BaseMoveUnsupported {
            path: source.relative.clone(),
        };
        if !kept {
            return Err(unsupported());
        }
        self.check_stamped(source, base, &facts)?;
        let declared = {
            let (vault, mut catalogue) = self.catalogue(source.root)?;
            catalogue.watch(base);
            catalogue.refresh(vault, Concern::Path(base));
            catalogue
                .bases()
                .find(|(path, _)| *path == base)
                .map(|(_, declared)| (declared.declaration.clone(), declared.copy))
        };
        let below = format!("{}/", source.relative);
        let holds_records_below = match declared {
            Some((Declaration::Sqlite(sqlite), false)) => self
                .entries_of(source.root, &sqlite)?
                .iter()
                .any(|entry| entry.path.starts_with(&below)),
            // Where its records are cannot be told.
            Some((Declaration::Unusable(_), false)) => match facts.id() {
                Some(id) => {
                    database_summary(source.vault.state_directory, id)?.is_some_and(|summary| summary.holds_records)
                }
                None => false,
            },
            _ => false,
        };
        if holds_records_below {
            return Err(unsupported());
        }
        Ok(())
    }

    /// Refuses to move a base whose database records its path while its sidecar does not name it: the path is all
    /// that leads to the database.
    fn check_stamped(&self, target: &Target<'_>, base: &str, facts: &SidecarFacts) -> Result<(), RecordIssue> {
        if matches!(facts, SidecarFacts::Read { id: HeldId::Absent, .. })
            && self.adoptable(target.root, base)?.is_some()
        {
            return Err(RecordIssue::BaseUnstamped { base: base.to_owned() });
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
        let id = match &facts {
            SidecarFacts::Read {
                id: HeldId::Invalid, ..
            } => {
                return Err(RecordIssue::InvalidDatabaseId { base: base.to_owned() });
            }
            SidecarFacts::Read { id: HeldId::Absent, .. } => self.adoptable(target.root, base)?,
            SidecarFacts::Read { .. } => facts.id().cloned(),
            SidecarFacts::Unreadable { .. } => {
                return Err(RecordIssue::UnreadableDeclaration { base: base.to_owned() });
            }
        };
        let Some(id) = id else {
            return Ok(());
        };
        let summary = database_summary(target.vault.state_directory, &id)?
            .ok_or_else(|| contextos_records::RecordsError::Missing { base: base.to_owned() })?;
        if summary.holds_records
            && summary.role == DatabaseRole::Primary
            && !self.is_copy(target, base, &id, &summary.owner.base)?
        {
            return Err(RecordIssue::BaseHoldsRecords { base: base.to_owned() });
        }
        Ok(())
    }

    fn is_copy(&self, target: &Target<'_>, base: &str, id: &DatabaseId, owner: &str) -> Result<bool, RecordIssue> {
        if owner != base && holds(target.vault, owner, id) {
            return Ok(true);
        }
        let (vault, mut catalogue) = self.catalogue(target.root)?;
        catalogue.watch(base);
        catalogue.refresh(vault, Concern::Every);
        Ok(catalogue.bases().any(|(path, declared)| path == base && declared.copy))
    }

    /// The database that the note at `note`, which has no `.base` beside it, is the stranded sidecar of.
    fn stranded_database(&self, target: &Target<'_>, note: &str) -> Result<Option<DatabaseId>, RecordIssue> {
        let Some(id) = target.vault.sidecar_facts(note).and_then(|facts| facts.id().cloned()) else {
            return Ok(None);
        };
        if database_summary(target.vault.state_directory, &id)?
            .is_none_or(|summary| summary.role != DatabaseRole::Primary)
        {
            return Ok(None);
        }
        let (vault, mut catalogue) = self.catalogue(target.root)?;
        catalogue.refresh(vault, Concern::Every);
        let held = catalogue
            .bases()
            .any(|(base, declared)| declared.id.as_ref() == Some(&id) && vault.root.path().join(base).is_file());
        Ok((!held).then_some(id))
    }

    /// Refuses to delete a stranded sidecar whose database holds records.
    fn check_stranded_removal(&self, target: &Target<'_>, note: &str) -> Result<(), RecordIssue> {
        let Some(id) = self.stranded_database(target, note)? else {
            return Ok(());
        };
        if database_summary(target.vault.state_directory, &id)?.is_some_and(|summary| summary.holds_records) {
            return Err(RecordIssue::SidecarDeleteUnsupported { path: note.to_owned() });
        }
        Ok(())
    }
}

fn has_extension(path: &str, wanted: &str) -> bool {
    Path::new(path).extension().is_some_and(|extension| extension == wanted)
}

#[cfg(test)]
#[path = "base_files_test.rs"]
mod tests;
