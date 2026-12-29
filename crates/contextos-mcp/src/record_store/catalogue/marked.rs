//! Which bases a database's marker speaks for, and what that means for them.
//!
//! A marker names its database's base and records folder. It speaks for a base unless the base's sidecar names that very
//! database as its primary store, when
//!
//! - the marker names the base's own path, or
//! - the base the marker names is no longer in the vault and the marker's folder is this base's folder.
//!
//! A marker whose database another base's sidecar names does not speak for a base, with two exceptions. It names the
//! base's own path, and the base claims the marker's folder, has notes in its folder, or has counted keys: it may be
//! the original and the other a copy of it. Or the base it names has gone, and no base holding the database claims the
//! marker's folder: the base over that folder may be the original, renamed.
//!
//! A database that holds no record and has counted no key has nothing to lose once the base its marker names has gone,
//! so it is passed over for any other base.
//!
//! When a marker speaks for a base, a database that is only a copy says nothing. A primary that can be read is adopted by
//! a base whose sidecar names none and whose path it records as its owner. Otherwise the base is refused, for reads,
//! writes, and server start: served as a base of notes, a new base, or a copy to build again, it would show records it
//! does not have and assign their keys again.
//!
//! A base whose sidecar names its database as primary consults no marker, since a folder index reads thousands of records
//! one at a time.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use contextos_fs::FileVersion;
use contextos_obsidian::{BaseSidecar, FrontmatterDocument};
use contextos_records::{
    DatabaseId, DatabaseRole, DatabaseSummary, PrimaryMarker, RecordsError, marker_files, primaries,
};

use super::super::declaration::{Declaration, Declared, DeclaringVault, Folder, Ownership, SqliteBase, sidecar_of};
use super::super::discovery::exists_exactly;
use super::super::error::RecordIssue;
use super::super::scan::{Place, holds_notes};
use super::{Catalogue, Concern, parent_of};

/// The refusal of one base, standing in place of what the base itself declares.
#[derive(Debug)]
pub(super) struct Marked {
    pub(super) declared: Declared,
    /// The database a marker speaks for the base with, or `None` when the markers themselves could not be read.
    database: Option<DatabaseId>,
}

/// The markers as last read, with the versions their files had just before.
#[derive(Debug)]
pub(super) struct Markers {
    versions: Vec<(PathBuf, Option<FileVersion>)>,
    held: Arc<[PrimaryMarker]>,
}

/// What a rebuild or a report needs of a refused base.
pub(crate) struct MarkedBase {
    pub(crate) issue: Arc<RecordIssue>,
    pub(crate) database: Option<DatabaseId>,
    /// Whether that database cannot be used, which is the one case a rebuild can lift.
    pub(crate) unusable: bool,
    /// What the base declares, when its sidecar still declares SQLite as its primary store.
    pub(crate) sqlite: Option<Arc<SqliteBase>>,
}

/// A base whose sidecar does not settle which database is its own.
struct Candidate {
    base: String,
    /// The id the sidecar holds, though not as a primary's.
    named: Option<DatabaseId>,
    /// Whether the sidecar names it as the primary store.
    primary: bool,
}

/// A database a marker speaks for a base with, and what it says of itself, or the code of why it cannot.
struct Speaking {
    id: DatabaseId,
    /// The base the marker names, when that is another than the one asked about, and so one no longer in the vault.
    gone: Option<String>,
    summary: Result<DatabaseSummary, &'static str>,
}

impl Catalogue {
    /// What is held against the base at `base` for the sake of a marker.
    pub(crate) fn marked(&self, base: &str) -> Option<MarkedBase> {
        let marked = self.marked.get(base)?;
        let Declaration::Unusable(issue) = &marked.declared.declaration else {
            return None;
        };
        let sqlite = self.bases.get(base).and_then(|watched| match &watched.declared {
            Some(Declared {
                declaration: Declaration::Sqlite(sqlite),
                ..
            }) => Some(Arc::clone(sqlite)),
            _ => None,
        });
        Some(MarkedBase {
            unusable: issue.lacks_database(),
            issue: Arc::clone(issue),
            database: marked.database.clone(),
            sqlite,
        })
    }

    /// Judges again every base the question concerns whose sidecar names no database or calls it a copy. `listed` is
    /// the marker files there are, when the records folder has just been listed.
    pub(super) fn find_marked(&mut self, vault: DeclaringVault<'_>, concern: Concern<'_>, listed: Option<&[PathBuf]>) {
        let candidates = self.candidates(concern);
        let refused: BTreeSet<String> = self.marked.keys().cloned().collect();
        let bases = &self.bases;
        self.marked.retain(|base, _| {
            bases.get(base).is_some_and(|watched| {
                watched.seen[0].is_some()
                    && watched
                        .declared
                        .as_ref()
                        .is_some_and(|declared| !concern.touches(base, declared))
            })
        });
        if candidates.is_empty() {
            return;
        }
        let markers = match self.markers(vault, listed) {
            Ok(markers) => markers,
            Err(error) => {
                self.refuse_unmarked(vault, &candidates, &Arc::new(RecordIssue::Database(error)));
                return;
            }
        };
        for candidate in candidates {
            let mut speaking = self.speaking(vault, &candidate, &markers);
            if self.refusal(&candidate, &speaking).is_none() {
                continue;
            }
            // Another base may hold the database: one renamed, or made, since the vault was last looked through.
            if !refused.contains(&candidate.base) {
                self.search(vault);
                self.read_bases(vault, Concern::Every);
                self.mark_copies(vault);
                speaking = self.speaking(vault, &candidate, &markers);
            }
            if let Some((issue, id)) = self.refusal(&candidate, &speaking) {
                self.refuse(candidate.base, Arc::new(issue), Some(id));
            }
        }
    }

    /// The databases, other than copies, that markers speak for the candidate with. Only these are opened.
    fn speaking(&self, vault: DeclaringVault<'_>, candidate: &Candidate, markers: &[PrimaryMarker]) -> Vec<Speaking> {
        markers
            .iter()
            // A marker does not speak against the sidecar that names its own database as the primary.
            .filter(|marker| !(candidate.primary && candidate.named.as_ref() == Some(&marker.id)))
            .filter(|marker| self.speaks(vault, &candidate.base, marker.owner.base == candidate.base, marker))
            .filter_map(|marker| {
                let summary = match self.unread_databases.get(&marker.id) {
                    Some(code) => Err(*code),
                    None => match vault.summary(&marker.id) {
                        Ok(Some(summary)) if summary.role == DatabaseRole::Secondary => return None,
                        Ok(Some(summary)) => Ok(summary),
                        Ok(None) => Err("records/database-missing"),
                        Err(error) => Err(error.code()),
                    },
                };
                let gone = (marker.owner.base != candidate.base).then(|| marker.owner.base.clone());
                let nothing_to_lose =
                    matches!(&summary, Ok(summary) if !summary.holds_records && !summary.counted_keys);
                if gone.is_some() && nothing_to_lose {
                    return None;
                }
                Some(Speaking {
                    gone,
                    id: marker.id.clone(),
                    summary,
                })
            })
            .collect()
    }

    /// The databases whose markers name the base that was at `origin` and speak for it at `base`, where it is now.
    ///
    /// # Errors
    ///
    /// Returns why the markers cannot be read.
    pub(crate) fn spoken_for(
        &mut self,
        vault: DeclaringVault<'_>,
        base: &str,
        origin: &str,
    ) -> Result<Vec<DatabaseId>, RecordsError> {
        let markers = self.markers(vault, None)?;
        Ok(markers
            .iter()
            .filter(|marker| marker.owner.base == origin && self.speaks(vault, base, true, marker))
            .map(|marker| marker.id.clone())
            .collect())
    }

    /// Whether the marker speaks for the base at `base`, told without opening its database. `named` says that it names
    /// that base.
    fn speaks(&self, vault: DeclaringVault<'_>, base: &str, named: bool, marker: &PrimaryMarker) -> bool {
        let folder = self
            .bases
            .get(base)
            .and_then(|watched| watched.declared.as_ref()?.folder.as_ref());
        let same_folder = folder.is_some_and(|folder| folder.path == marker.owner.folder);
        if !(named || same_folder && !exists_exactly(vault.root.path(), &marker.owner.base)) {
            return false;
        }
        if !self.held_by_another(base, &marker.id) {
            return true;
        }
        if !named {
            return !self.claimed_by_a_holder(base, &marker.id, &marker.owner.folder);
        }
        same_folder
            || counts_keys(vault, base)
            || folder.is_some_and(|folder| holds_notes(self, vault.root.path(), Place { base, folder }))
    }

    /// Whether a base other than the one at `base` names the database `id` and itself claims `folder`. A base refused
    /// for having left that folder claims it only for the database's sake.
    fn claimed_by_a_holder(&self, base: &str, id: &DatabaseId, folder: &str) -> bool {
        self.bases.iter().any(|(other, watched)| {
            other != base
                && watched.declared.as_ref().is_some_and(|declared| {
                    let left = matches!(&declared.declaration, Declaration::Unusable(issue)
                        if matches!(issue.as_ref(), RecordIssue::FolderChanged { .. }));
                    declared.id.as_ref() == Some(id)
                        && !left
                        && declared.folder.as_ref().is_some_and(|held| held.path == folder)
                })
        })
    }

    /// Why the candidate is refused for what markers speak for it with, and the database that says so.
    fn refusal(&self, candidate: &Candidate, speaking: &[Speaking]) -> Option<(RecordIssue, DatabaseId)> {
        let base = || candidate.base.clone();
        let unusable = speaking.iter().find_map(|speaking| {
            let code = speaking.summary.as_ref().err()?;
            Some((speaking, *code))
        });
        if let Some((speaking, code)) = unusable {
            let database = speaking.id.as_ref().to_owned();
            let issue = match &speaking.gone {
                Some(gone) => RecordIssue::Orphaned {
                    base: base(),
                    gone: gone.clone(),
                    database,
                    code,
                    readable: false,
                },
                None => RecordIssue::Marked {
                    base: base(),
                    database,
                    code,
                },
            };
            return Some((issue, speaking.id.clone()));
        }
        let first = speaking.first()?;
        let adopted = speaking.len() == 1
            && candidate.named.is_none()
            && first
                .summary
                .as_ref()
                .is_ok_and(|summary| summary.owner.base == candidate.base)
            && !self.held_by_another(&candidate.base, &first.id);
        // A stranded sidecar of the database refuses its folder already, and says what to put right.
        let stranded = self.stranded.values().any(|stranded| {
            stranded.id.as_ref() == Some(&first.id)
                && stranded.folder.as_ref().map(|folder| &folder.path) == self.folder_of(&candidate.base)
        });
        if adopted || stranded {
            return None;
        }
        let database = first.id.as_ref().to_owned();
        let issue = match &first.gone {
            _ if speaking.len() > 1 => RecordIssue::DatabaseAmbiguous { base: base() },
            Some(gone) => RecordIssue::Orphaned {
                base: base(),
                gone: gone.clone(),
                database,
                code: "records/database-unnamed",
                readable: true,
            },
            None => RecordIssue::DatabaseUnnamed { base: base(), database },
        };
        Some((issue, first.id.clone()))
    }

    /// Why nothing may be made or adopted for the base at `base`: a database that a marker speaks for it with cannot
    /// be used.
    ///
    /// # Errors
    ///
    /// Returns why the markers cannot be read.
    pub(crate) fn unusable_speaking(
        &mut self,
        vault: DeclaringVault<'_>,
        base: &str,
    ) -> Result<Option<RecordIssue>, RecordsError> {
        let markers = self.markers(vault, None)?;
        let candidate = Candidate {
            base: base.to_owned(),
            named: None,
            primary: false,
        };
        let speaking = self.speaking(vault, &candidate, &markers);
        Ok(self
            .refusal(&candidate, &speaking)
            .map(|(issue, _)| issue)
            .filter(RecordIssue::lacks_database))
    }

    /// Every marker, read again only when one was added, removed, or replaced: a base of notes asks at each of its
    /// files.
    fn markers(
        &mut self,
        vault: DeclaringVault<'_>,
        listed: Option<&[PathBuf]>,
    ) -> Result<Arc<[PrimaryMarker]>, RecordsError> {
        let files = match listed {
            Some(files) => files.to_vec(),
            None => marker_files(vault.state_directory)?,
        };
        let versions: Vec<_> = files
            .into_iter()
            .map(|file| {
                let version = std::fs::metadata(&file)
                    .ok()
                    .map(|metadata| FileVersion::from(&metadata));
                (file, version)
            })
            .collect();
        if let Some(markers) = self.markers.as_ref().filter(|markers| markers.versions == versions) {
            return Ok(Arc::clone(&markers.held));
        }
        self.markers = None;
        let held: Arc<[PrimaryMarker]> = primaries(vault.state_directory)?.into();
        self.markers = Some(Markers {
            versions,
            held: Arc::clone(&held),
        });
        Ok(held)
    }

    fn candidates(&self, concern: Concern<'_>) -> Vec<Candidate> {
        self.bases
            .iter()
            .filter_map(|(base, watched)| {
                let declared = watched.declared.as_ref()?;
                // A copy is judged too: a marker may name a database of its own that its sidecar should name instead.
                let settled = matches!(declared.declaration, Declaration::Unusable(_))
                    || matches!(&declared.declaration, Declaration::Sqlite(sqlite)
                        if sqlite.ownership == Ownership::Recorded && !declared.marked_copy);
                if settled || watched.seen[0].is_none() || !concern.touches(base, declared) {
                    return None;
                }
                if self.answered_by_a_narrower_base(concern, base, declared) {
                    return None;
                }
                Some(Candidate {
                    base: base.clone(),
                    named: declared.id.clone(),
                    primary: matches!(declared.declaration, Declaration::Sqlite(_)) && !declared.marked_copy,
                })
            })
            .collect()
    }

    /// Whether the question is about a path that a base of a narrower folder, naming its database, answers for.
    fn answered_by_a_narrower_base(&self, concern: Concern<'_>, base: &str, declared: &Declared) -> bool {
        // Whether the base of a narrower folder reaches the files in question.
        let reaches = |folder: &Folder| match concern {
            Concern::Every => false,
            Concern::Path(path) => path != base && path != sidecar_of(base) && folder.holds(path),
            // A base defined in the folder itself is judged, as it is when its own two files are asked about.
            Concern::Folder(walked) => parent_of(base) != walked && folder.covers(walked),
        };
        let depth = declared.folder.as_ref().map_or(0, |folder| folder.path.len());
        self.bases.values().any(|watched| {
            watched.declared.as_ref().is_some_and(|other| {
                matches!(other.declaration, Declaration::Sqlite(_))
                    && other.id.is_some()
                    && !other.marked_copy
                    && other
                        .folder
                        .as_ref()
                        .is_some_and(|folder| folder.path.len() > depth && reaches(folder))
            })
        })
    }

    /// Whether the sidecar of a base other than the one at `base` names the database `id`.
    pub(crate) fn held_by_another(&self, base: &str, id: &DatabaseId) -> bool {
        self.bases.iter().any(|(other, watched)| {
            other != base
                && watched
                    .declared
                    .as_ref()
                    .is_some_and(|declared| declared.id.as_ref() == Some(id))
        })
    }

    /// Refuses, for want of the markers, each candidate that could have records in a database: one with a sidecar, or
    /// any at all while a database is named by no base. A base sharing its folder with one that names its database is
    /// left, since refusing it would refuse that base too.
    fn refuse_unmarked(&mut self, vault: DeclaringVault<'_>, candidates: &[Candidate], issue: &Arc<RecordIssue>) {
        let held = self.held();
        let unheld = self.databases.iter().any(|id| !held.contains(id));
        for candidate in candidates {
            let sidecar = vault.root.path().join(sidecar_of(&candidate.base)).is_file();
            let folder = self.folder_of(&candidate.base);
            let shared = folder.is_some()
                && self.bases.iter().any(|(other, watched)| {
                    *other != candidate.base
                        && watched.declared.as_ref().is_some_and(|declared| declared.id.is_some())
                        && self.folder_of(other) == folder
                });
            if (sidecar || unheld) && !shared {
                self.refuse(candidate.base.clone(), Arc::clone(issue), None);
            }
        }
    }

    fn folder_of(&self, base: &str) -> Option<&String> {
        let folder = self.bases.get(base)?.declared.as_ref()?.folder.as_ref()?;
        Some(&folder.path)
    }

    fn refuse(&mut self, base: String, issue: Arc<RecordIssue>, database: Option<DatabaseId>) {
        let folder = self
            .bases
            .get(&base)
            .and_then(|watched| watched.declared.as_ref()?.folder.clone());
        let declared = Declared {
            declaration: Declaration::Unusable(issue),
            folder,
            template: None,
            id: None,
            copy: false,
            marked_copy: false,
        };
        self.marked.insert(base, Marked { declared, database });
    }
}

/// Whether the sidecar of the base at `base` has counted any key.
fn counts_keys(vault: DeclaringVault<'_>, base: &str) -> bool {
    vault
        .text(&sidecar_of(base))
        .and_then(|(text, _)| FrontmatterDocument::try_from(text.as_str()).ok())
        .and_then(|document| BaseSidecar::try_from(document.frontmatter()).ok())
        .is_some_and(|sidecar| sidecar.series().iter().any(|series| series.last_id() > 0))
}
