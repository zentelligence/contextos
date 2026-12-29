//! A base moved by a tool takes the register's record of where it is with it, since its path is all that leads to its
//! row once it loses its id.

use std::path::Path;

use contextos_core::{MoveMutation, RecordStoreError, VaultRootId};
use contextos_records::{BaseLocation, BaseSummary};

use super::VaultRecords;
use super::catalogue::Concern;
use super::declaration::{HeldId, Storage, sidecar_of};
use super::discovery::discover;
use super::error::RecordIssue;
use super::identity::holds;
use super::ownership::Register;

impl VaultRecords {
    /// Refuses to move the base at `base` while the database holding its records cannot be read, since the register
    /// could not follow.
    pub(super) fn check_followers(&self, root: VaultRootId, base: &str) -> Result<(), RecordIssue> {
        let (_, mut catalogue) = self.catalogue(root)?;
        catalogue.watch(base);
        drop(catalogue);
        let (register, catalogue) = self.judged(root, Concern::Path(base))?;
        let Some(stated) = catalogue.stated(base).filter(|stated| stated.is_primary()) else {
            return Ok(());
        };
        let code = match register {
            Register::Unusable(why) => why.refusing(base).code(),
            Register::Absent if stated.id != HeldId::Absent => "records/database-missing",
            Register::Absent | Register::Rows(_) => return Ok(()),
        };
        Err(RecordIssue::Unfollowable {
            base: base.to_owned(),
            code,
        })
    }

    /// As the record store port's `moved`: the request's files are at their destination. A failure here has the move
    /// put back.
    pub(super) fn follow_move(&self, request: &MoveMutation) -> Result<(), RecordStoreError> {
        let root = request.destination.root_id();
        if request.source.root_id() != root {
            return Ok(());
        }
        let from = request.source.portable_relative();
        let to = request.destination.portable_relative();
        let on_disk: &Path = (&request.destination).into();
        let moved: Vec<(String, String)> = if on_disk.is_dir() {
            discover(on_disk)
                .into_iter()
                .map(|below| (format!("{from}/{below}"), format!("{to}/{below}")))
                .collect()
        } else if Path::new(&to).extension().is_some_and(|extension| extension == "base") {
            vec![(from, to)]
        } else {
            Vec::new()
        };
        for (from, to) in moved {
            self.follow_base(root, &from, &to)?;
        }
        Ok(())
    }

    /// Records that the base that was at `from` is at `to`.
    fn follow_base(&self, root: VaultRootId, from: &str, to: &str) -> Result<(), RecordIssue> {
        let Some((vault, _)) = self.vault(root) else {
            return Ok(());
        };
        let id = vault
            .sidecar_facts(&sidecar_of(to))
            .and_then(|facts| facts.id().cloned());
        let (_, mut catalogue) = self.catalogue(root)?;
        catalogue.watch(to);
        drop(catalogue);
        let (register, catalogue) = self.judged(root, Concern::Path(to))?;
        let primary = catalogue
            .stated(to)
            .is_some_and(|stated| matches!(stated.storage, Storage::Primary(_)));
        let folder = catalogue.declared(to).and_then(|declared| declared.folder.clone());
        drop(catalogue);
        let rows: &[BaseSummary] = match &register {
            Register::Rows(rows) => rows,
            Register::Unusable(why) if primary => return Err(why.refusing(to)),
            Register::Absent | Register::Unusable(_) => return Ok(()),
        };
        // A row some other base still holds under the path it records is that base's, and this one a copy of it.
        let row = match &id {
            Some(id) => rows
                .iter()
                .find(|row| row.base.id == *id)
                .filter(|row| row.base.location.path == from || !holds(vault, &row.base.location.path, id)),
            None => rows.iter().find(|row| row.base.location.path == from),
        };
        let Some(row) = row else {
            return Ok(());
        };
        let held = &row.base.location;
        let location = BaseLocation {
            path: to.to_owned(),
            folder: folder
                .as_ref()
                .map_or_else(|| held.folder.clone(), |folder| folder.path.clone()),
            includes_subfolders: folder.map_or(held.includes_subfolders, |folder| folder.includes_subfolders),
        };
        self.relocate(root, &row.base.id, &location)
            .map_err(|issue| issue.about(to))
    }
}
