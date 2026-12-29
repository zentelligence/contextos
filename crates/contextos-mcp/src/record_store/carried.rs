//! A base moved by a tool takes its database's record of where it is with it: the owner the database holds, and its
//! marker, both name the base by path. Left naming the old path, they would not be found for the base once it lost
//! its id.

use std::path::Path;

use contextos_core::{MoveMutation, RecordStoreError, VaultRootId};
use contextos_records::{DatabaseId, DatabaseRole, Owner, claim_database, mark_primary};

use super::VaultRecords;
use super::catalogue::Concern;
use super::declaration::{Folder, SidecarFacts, sidecar_of};
use super::discovery::{discover, exists_exactly};
use super::error::RecordIssue;

/// A database that goes where its base goes, and the folder it records.
struct Follower {
    id: DatabaseId,
    owner: Owner,
}

impl VaultRecords {
    /// Refuses to move the base at `base` while a database that is its own cannot be read, since it could not follow.
    pub(super) fn check_followers(&self, root: VaultRootId, base: &str) -> Result<(), RecordIssue> {
        self.followers(root, base, base).map(|_| ())
    }

    /// As the record store port's `moved`: the request's files are at their destination.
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
            let Some((vault, _)) = self.vault(root) else {
                break;
            };
            for follower in self.followers(root, &from, &to)? {
                claim_database(vault.state_directory, &follower.id, &follower.owner).map_err(RecordIssue::from)?;
                mark_primary(vault.state_directory, &follower.id, &follower.owner).map_err(RecordIssue::from)?;
            }
        }
        Ok(())
    }

    /// The primary databases of the base that was at `origin` and whose files are now at `base`.
    fn followers(&self, root: VaultRootId, origin: &str, base: &str) -> Result<Vec<Follower>, RecordIssue> {
        let Some((vault, _)) = self.vault(root) else {
            return Ok(Vec::new());
        };
        let facts = vault.sidecar_facts(&sidecar_of(base));
        let named = facts.as_ref().and_then(SidecarFacts::id).cloned();
        let (spoken, folder) = {
            let (vault, mut catalogue) = self.catalogue(root)?;
            catalogue.watch(base);
            catalogue.refresh(vault, Concern::Path(base));
            let spoken = catalogue.spoken_for(vault, base, origin)?;
            let folder = catalogue
                .bases()
                .find(|(path, _)| *path == base)
                .and_then(|(_, declared)| declared.folder.clone());
            (spoken, folder)
        };
        let mut ids = spoken.clone();
        match &named {
            Some(id) => ids.push(id.clone()),
            None => ids.extend(vault.databases_owned_by(origin)),
        }
        ids.sort_by(|one, other| one.as_ref().cmp(other.as_ref()));
        ids.dedup();
        let mut followers = Vec::new();
        for id in ids {
            let held = spoken.contains(&id)
                || (named.as_ref() == Some(&id) && facts.as_ref().is_some_and(SidecarFacts::is_sqlite));
            let code = match vault.summary(&id) {
                Ok(Some(summary)) => {
                    let theirs = spoken.contains(&id)
                        || summary.owner.base == origin
                        || !exists_exactly(vault.root.path(), &summary.owner.base);
                    if summary.role == DatabaseRole::Primary && theirs {
                        followers.push(Follower {
                            owner: owner_at(base, folder.as_ref(), summary.owner),
                            id,
                        });
                    }
                    continue;
                }
                Ok(None) => "records/database-missing",
                Err(error) => error.code(),
            };
            if held {
                return Err(RecordIssue::Unfollowable {
                    base: origin.to_owned(),
                    code,
                });
            }
        }
        Ok(followers)
    }
}

/// The owner to record for the base now at `base`, keeping the folder held when the base declares none.
fn owner_at(base: &str, folder: Option<&Folder>, held: Owner) -> Owner {
    let (folder, includes_subfolders) = folder.map_or((held.folder, held.includes_subfolders), |folder| {
        (folder.path.clone(), folder.includes_subfolders)
    });
    Owner {
        base: base.to_owned(),
        folder,
        includes_subfolders,
    }
}
