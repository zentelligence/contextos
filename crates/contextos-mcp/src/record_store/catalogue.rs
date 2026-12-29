//! The bases of one vault and what each declares, read once and read again only when one of their files changes.
//!
//! Every `.base` file is found the first time the vault is asked about, again whenever a record database appears that
//! was not there before, since another server on the vault may have made its base, and again whenever a base of
//! records is found to have gone or a sidecar no longer names its database, since either may have been renamed.
//! Otherwise a base is looked at again only by comparing the metadata of its `.base` file, sidecar, and template with
//! what was seen last: for a question about one path, the bases whose records folder holds it; for an enumeration or a
//! write, which list the records, every base. A vault with no base costs nothing after the first look.
//!
//! A sidecar left behind when its `.base` file alone was renamed is found at those same searches, and only when some
//! database is held by no base: then every note with no `.base` beside it is read for a `database_id`. That costs a
//! read of the vault's notes, once for each such search, while the database stays unheld. A base whose sidecar is gone,
//! or no longer speaks of the database that names the base as its owner, is found then too. A database that could not
//! be read for that is asked again at every question until it can be.
//!
//! A base whose database is named only by a marker is judged in [`marked`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use contextos_fs::FileVersion;
use contextos_records::{DatabaseId, DatabaseRole, list_records_folder};

use super::declaration::{Asked, BaseToRead, DATABASE_ID, Declaration, Declared, DeclaringVault, Folder, sidecar_of};
use super::discovery::{discover, exists_exactly, unpaired_notes};
use super::error::RecordIssue;
use super::record_name;

mod marked;

pub(crate) use self::marked::MarkedBase;
use self::marked::{Marked, Markers};

/// The versions of a base's `.base` file, sidecar, and template, `None` for one that is not there.
type Seen = [Option<FileVersion>; 3];

#[derive(Debug, Default)]
struct Watched {
    seen: Seen,
    /// `None` until the base has been read.
    declared: Option<Declared>,
}

impl Watched {
    /// Reads the base again if any of its files changed, returning whether it was a base of records and has gone, or
    /// no longer names its database.
    fn read(&mut self, vault: DeclaringVault<'_>, base: &str) -> bool {
        let template = self.declared.as_ref().and_then(|declared| declared.template.as_deref());
        let seen = versions(vault, base, template);
        // A base that cannot be served is read every time, since its remedy may be a file not watched.
        let settled = self
            .declared
            .as_ref()
            .is_some_and(|declared| match &declared.declaration {
                Declaration::Unusable(_) | Declaration::Copied(Err(_)) => false,
                Declaration::Sqlite(sqlite) => sqlite.folder_check == Asked::Answered,
                Declaration::Notes | Declaration::Copied(Ok(_)) => true,
            });
        if settled && seen == self.seen {
            return false;
        }
        if seen[0].is_none() {
            self.seen = seen;
            return self.gone();
        }
        let declared = Declared::from(BaseToRead {
            vault,
            base,
            previous_folder: self.declared.as_ref().and_then(|declared| declared.folder.clone()),
        });
        self.seen = versions(vault, base, declared.template.as_deref());
        // A sidecar that named a database and is no longer there to do so may have been renamed.
        let sidecar_lost =
            declared.id.is_none() && self.declared.as_ref().is_some_and(|previous| previous.id.is_some());
        self.declared = Some(declared);
        sidecar_lost
    }

    /// Whether the base, as last read, keeps its records in notes and names no database.
    fn passes_for_notes(&self) -> bool {
        self.declared.as_ref().is_some_and(|declared| {
            declared.id.is_none() && matches!(declared.declaration, Declaration::Notes | Declaration::Copied(_))
        })
    }

    /// Notes that there is no such base, returning whether there was one of records.
    fn gone(&mut self) -> bool {
        let had_records = self
            .declared
            .as_ref()
            .is_some_and(|declared| declared.id.is_some() || !matches!(declared.declaration, Declaration::Notes));
        self.declared = Some(Declared {
            declaration: Declaration::Notes,
            folder: None,
            template: None,
            id: None,
            copy: false,
            marked_copy: false,
        });
        had_records
    }
}

/// Which bases a question needs to be up to date.
#[derive(Clone, Copy)]
pub(super) enum Concern<'a> {
    Every,
    /// The base or sidecar at this path, and the bases whose folder holds it.
    Path(&'a str),
    /// What [`Concern::Path`] needs for each file directly in this folder.
    Folder(&'a str),
}

impl Concern<'_> {
    /// Whether the question needs the base at `base` to be up to date.
    fn touches(self, base: &str, declared: &Declared) -> bool {
        match self {
            Self::Every => true,
            Self::Path(path) => {
                path == base
                    || path == sidecar_of(base)
                    || declared
                        .folder
                        .as_ref()
                        .is_some_and(|folder| folder.holds(path) || folder.covers(path))
            }
            Self::Folder(walked) => {
                // The base's sidecar lies beside it, and a records folder may bear the name of a note.
                parent_of(base) == walked
                    || declared.folder.as_ref().is_some_and(|folder| {
                        folder.covers(walked) || (parent_of(&folder.path) == walked && record_name(&folder.path))
                    })
            }
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Catalogue {
    discovered: bool,
    /// The record databases there were when the vault was last searched for bases.
    databases: BTreeSet<DatabaseId>,
    bases: BTreeMap<String, Watched>,
    /// Sidecars left with no `.base` file beside them, by the path that file would have.
    stranded: BTreeMap<String, Declared>,
    /// Bases that would pass for bases of notes although a database holds their records. Each stands in place of what
    /// the base itself declares.
    unnamed: BTreeMap<String, Declared>,
    /// Bases refused because a marker says they have a primary database that cannot be used. Each stands in place of
    /// what the base itself declares.
    marked: BTreeMap<String, Marked>,
    markers: Option<Markers>,
    /// Sidecars left with no `.base` file whose database could not yet be read.
    unread_sidecars: BTreeSet<String>,
    /// Databases no base names that could not yet be read, each with the code of why. Each was asked at this very
    /// question, so nothing need wait on a locked one twice.
    unread_databases: BTreeMap<DatabaseId, &'static str>,
    /// How many times the bases have been asked about, for tests of what a walk of a folder costs.
    #[cfg(test)]
    pub(super) refreshes: usize,
}

impl Catalogue {
    /// Takes note of a `.base` path, so that a base made after discovery is looked at.
    pub(super) fn watch(&mut self, base: &str) {
        self.bases.entry(base.to_owned()).or_default();
    }

    pub(super) fn refresh(&mut self, vault: DeclaringVault<'_>, concern: Concern<'_>) {
        #[cfg(test)]
        {
            self.refreshes += 1;
        }
        // Listed before the search, so that a database appearing during it brings about another. The markers are
        // taken from the same reading of the folder.
        let listing = list_records_folder(vault.state_directory)
            .inspect_err(|error| tracing::warn!(kind = %error.kind(), "the record databases could not be listed"))
            .ok();
        let databases = listing
            .as_ref()
            .map_or_else(|| self.databases.clone(), |listing| listing.databases.clone());
        // A database that has gone may have been all that was keeping a base from passing for one of notes.
        let mut searched = !self.discovered || databases != self.databases;
        if searched {
            self.search(vault);
        }
        self.databases = databases;
        if self.read_bases(vault, concern) {
            searched = true;
            self.search(vault);
            self.read_bases(vault, concern);
        }
        self.drop_named(vault);
        if self.drop_reunited(vault) || searched {
            self.find_stranded(vault);
            self.find_unnamed(vault);
        } else {
            self.retry_unread(vault);
        }
        self.mark_copies(vault);
        let markers = listing.as_ref().map(|listing| listing.markers.as_slice());
        self.find_marked(vault, concern, markers);
    }

    /// Searches the vault again at the next question, whatever has changed.
    pub(super) fn search_again(&mut self) {
        self.discovered = false;
    }

    fn search(&mut self, vault: DeclaringVault<'_>) {
        for base in discover(vault.root.path()) {
            self.watch(&base);
        }
        self.discovered = true;
    }

    /// Brings the bases the question concerns up to date, returning whether a base of records has gone.
    fn read_bases(&mut self, vault: DeclaringVault<'_>, concern: Concern<'_>) -> bool {
        let mut gone = false;
        for (base, watched) in &mut self.bases {
            let concerned = watched
                .declared
                .as_ref()
                .is_none_or(|declared| concern.touches(base, declared));
            if concerned {
                gone |= watched.read(vault, base);
            }
        }
        gone
    }

    /// Forgets each stranded sidecar that is no longer stranded, returning whether any was forgotten.
    fn drop_reunited(&mut self, vault: DeclaringVault<'_>) -> bool {
        let held = self.held();
        let before = self.stranded.len();
        self.stranded.retain(|base, declared| {
            !vault.root.path().join(base).is_file()
                && declared.id.as_ref().is_some_and(|id| {
                    !held.contains(id)
                        && vault
                            .sidecar_facts(&sidecar_of(base))
                            .is_some_and(|facts| facts.id() == Some(id))
                })
        });
        self.stranded.len() < before
    }

    fn find_stranded(&mut self, vault: DeclaringVault<'_>) {
        self.unread_sidecars.clear();
        let held = self.held();
        if self.databases.iter().all(|id| held.contains(id)) {
            return;
        }
        for sidecar in unpaired_notes(vault.root.path()) {
            self.strand(vault, sidecar);
        }
    }

    /// Takes the note at `sidecar`, which has no `.base` file beside it, for a stranded sidecar when it names a primary
    /// database that no base holds.
    fn strand(&mut self, vault: DeclaringVault<'_>, sidecar: String) {
        let base = format!("{}.base", sidecar.strip_suffix(".md").unwrap_or(&sidecar));
        if vault.root.path().join(&base).is_file()
            || !vault.text(&sidecar).is_some_and(|(text, _)| text.contains(DATABASE_ID))
        {
            return;
        }
        let Some(facts) = vault.sidecar_facts(&sidecar) else {
            return;
        };
        let held = self.held();
        let Some(id) = facts
            .id()
            .filter(|id| self.databases.contains(id) && !held.contains(id))
        else {
            return;
        };
        let summary = match vault.summary(id) {
            // A copy left behind holds nothing its notes do not.
            Ok(Some(summary)) if summary.role == DatabaseRole::Primary => summary,
            Ok(_) => return,
            Err(error) => {
                tracing::warn!(
                    code = error.code(),
                    "the database of a stranded sidecar could not be read"
                );
                self.unread_sidecars.insert(sidecar);
                return;
            }
        };
        self.stranded.insert(
            base,
            Declared {
                declaration: Declaration::Unusable(Arc::new(RecordIssue::SidecarStranded { sidecar })),
                folder: Some(Folder {
                    path: summary.owner.folder,
                    includes_subfolders: summary.owner.includes_subfolders,
                }),
                template: None,
                id: Some(id.clone()),
                copy: false,
                marked_copy: false,
            },
        );
    }

    /// Asks again of each database that could not be read when it was last looked for.
    fn retry_unread(&mut self, vault: DeclaringVault<'_>) {
        for sidecar in std::mem::take(&mut self.unread_sidecars) {
            self.strand(vault, sidecar);
        }
        for id in std::mem::take(&mut self.unread_databases).into_keys() {
            if self.databases.contains(&id) && !self.held().contains(&id) {
                self.name_owner(vault, id);
            }
        }
    }

    /// Forgets each base that again says for itself where its records are, or has gone.
    fn drop_named(&mut self, vault: DeclaringVault<'_>) {
        let Self { bases, unnamed, .. } = self;
        unnamed.retain(|base, _| {
            bases.get_mut(base).is_some_and(|watched| {
                watched.read(vault, base);
                watched.seen[0].is_some() && watched.passes_for_notes()
            })
        });
    }

    fn find_unnamed(&mut self, vault: DeclaringVault<'_>) {
        self.unread_databases.clear();
        let mut held = self.held();
        held.extend(self.stranded.values().filter_map(|declared| declared.id.clone()));
        let unheld: Vec<DatabaseId> = self.databases.difference(&held).cloned().collect();
        for id in unheld {
            self.name_owner(vault, id);
        }
    }

    /// Refuses the base that the database `id` records as its owner, when the base would pass for one of notes.
    fn name_owner(&mut self, vault: DeclaringVault<'_>, id: DatabaseId) {
        let owner = match vault.summary(&id) {
            Ok(Some(summary)) if summary.holds_records && summary.role == DatabaseRole::Primary => summary.owner,
            Ok(_) => return,
            Err(error) => {
                tracing::warn!(code = error.code(), "a record database no base names could not be read");
                self.unread_databases.insert(id, error.code());
                return;
            }
        };
        let Some(watched) = self.bases.get_mut(&owner.base) else {
            return;
        };
        watched.read(vault, &owner.base);
        if watched.seen[0].is_none() || !watched.passes_for_notes() {
            return;
        }
        let issue = RecordIssue::DatabaseUnnamed {
            base: owner.base.clone(),
            database: id.as_ref().to_owned(),
        };
        self.unnamed.insert(
            owner.base,
            Declared {
                declaration: Declaration::Unusable(Arc::new(issue)),
                folder: Some(Folder {
                    path: owner.folder,
                    includes_subfolders: owner.includes_subfolders,
                }),
                template: None,
                id: None,
                copy: false,
                marked_copy: false,
            },
        );
    }

    /// The standing refusal of the base at `base` when a database holds its records and its sidecar does not say so.
    pub(super) fn unnamed(&self, base: &str) -> Option<Arc<RecordIssue>> {
        let marked = self.marked.get(base).map(|marked| &marked.declared);
        match &marked.or_else(|| self.unnamed.get(base))?.declaration {
            Declaration::Unusable(issue) => Some(Arc::clone(issue)),
            Declaration::Notes | Declaration::Copied(_) | Declaration::Sqlite(_) => None,
        }
    }

    /// The databases some base's sidecar names.
    fn held(&self) -> BTreeSet<DatabaseId> {
        self.bases
            .values()
            .filter_map(|watched| watched.declared.as_ref()?.id.clone())
            .collect()
    }

    /// Marks every base that holds a database another has the better claim to. The owner the database records is
    /// never a copy; when none of those holding it is the owner, which is the original cannot be told, so all are.
    fn mark_copies(&mut self, vault: DeclaringVault<'_>) {
        let mut holders: BTreeMap<DatabaseId, Vec<String>> = BTreeMap::new();
        for (base, watched) in &mut self.bases {
            if let Some(declared) = &mut watched.declared {
                declared.copy = false;
                if let Some(id) = &declared.id {
                    holders.entry(id.clone()).or_default().push(base.clone());
                }
            }
        }
        for (id, mut bases) in holders {
            if bases.len() < 2 {
                continue;
            }
            // Some may not have been looked at since they were renamed or changed.
            bases.retain(|base| {
                self.bases.get_mut(base).is_some_and(|watched| {
                    if !exists_exactly(vault.root.path(), base) {
                        watched.gone();
                        return false;
                    }
                    watched.read(vault, base);
                    watched
                        .declared
                        .as_ref()
                        .is_some_and(|declared| declared.id.as_ref() == Some(&id))
                })
            });
            if bases.len() < 2 {
                continue;
            }
            let owner = vault.summary(&id).ok().flatten().map(|summary| summary.owner.base);
            let original = owner.filter(|owner| bases.contains(owner));
            for base in bases.iter().filter(|base| Some(*base) != original.as_ref()) {
                if let Some(declared) = self.bases.get_mut(base).and_then(|watched| watched.declared.as_mut()) {
                    declared.copy = true;
                }
            }
        }
    }

    /// Every base that has been read.
    pub(super) fn bases(&self) -> impl Iterator<Item = (&str, &Declared)> {
        self.bases
            .iter()
            .filter_map(|(base, watched)| {
                let marked = self.marked.get(base).map(|marked| &marked.declared);
                let declared = marked
                    .or_else(|| self.unnamed.get(base))
                    .or(watched.declared.as_ref())?;
                Some((base.as_str(), declared))
            })
            .chain(self.stranded.iter().map(|(base, declared)| (base.as_str(), declared)))
    }

    /// Whether `note` is the sidecar of a known base.
    pub(super) fn is_sidecar(&self, note: &str) -> bool {
        note.strip_suffix(".md").is_some_and(|stem| {
            let base = format!("{stem}.base");
            self.bases.contains_key(&base) || self.stranded.contains_key(&base)
        })
    }
}

/// The folder the vault-relative `path` is directly in.
fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn versions(vault: DeclaringVault<'_>, base: &str, template: Option<&str>) -> Seen {
    let version = |relative: &str| {
        std::fs::metadata(vault.root.path().join(relative))
            .ok()
            .map(|metadata| FileVersion::from(&metadata))
    };
    [version(base), version(&sidecar_of(base)), template.and_then(version)]
}
