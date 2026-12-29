//! Bases whose sidecar names no database, or calls it a copy, while a marker says they have a primary one that cannot
//! be used. Such a base is refused: served as a base of notes, a new base, or a copy to build again, it would show
//! records it does not have and assign their keys again.
//!
//! Markers are read only for those bases. A base whose sidecar names its database never consults them, since a folder
//! index reads thousands of records one at a time.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use contextos_fs::FileVersion;
use contextos_records::{DatabaseId, PrimaryMarker, RecordsError, database_summary, marker_files, primaries};

use super::super::declaration::{Declaration, Declared, DeclaringVault, SqliteBase, sidecar_of};
use super::super::discovery::unpaired_notes;
use super::super::error::RecordIssue;
use super::{Catalogue, Concern};

/// The refusal of one base, standing in place of what the base itself declares.
#[derive(Debug)]
pub(super) struct Marked {
    pub(super) declared: Declared,
    /// The marked database that cannot be used, or `None` when the markers themselves could not be read.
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
    /// What the base declares, when its sidecar still declares SQLite as its primary store.
    pub(crate) sqlite: Option<Arc<SqliteBase>>,
}

/// A base whose sidecar does not settle which database is its own.
struct Candidate {
    base: String,
    /// The id the sidecar calls a copy.
    copy_of: Option<DatabaseId>,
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
            issue: Arc::clone(issue),
            database: marked.database.clone(),
            sqlite,
        })
    }

    /// Judges again every base the question concerns whose sidecar names no database or calls it a copy.
    pub(super) fn find_marked(&mut self, vault: DeclaringVault<'_>, concern: Concern<'_>) {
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
        let markers = match self.markers(vault) {
            Ok(markers) => markers,
            Err(error) => {
                self.refuse_unmarked(vault, &candidates, &Arc::new(RecordIssue::Database(error)));
                return;
            }
        };
        for candidate in candidates {
            let mut unusable = unusable(vault, &candidate, &markers, &self.unread_databases);
            if unusable.is_empty() {
                continue;
            }
            // Another base may hold the database: one renamed, or made, since the vault was last looked through.
            if !refused.contains(&candidate.base) {
                self.search(vault);
            }
            self.read_bases(vault, Concern::Every);
            self.mark_copies(vault);
            unusable.retain(|(id, _)| !self.held_by_another(&candidate.base, id));
            if let Some((id, code)) = unusable.into_iter().next() {
                let issue = RecordIssue::Marked {
                    base: candidate.base.clone(),
                    database: id.as_ref().to_owned(),
                    code,
                };
                self.refuse(candidate.base, Arc::new(issue), Some(id));
            }
        }
    }

    /// Every marker, read again only when one was added, removed, or replaced: a base of notes asks at each of its
    /// files.
    fn markers(&mut self, vault: DeclaringVault<'_>) -> Result<Arc<[PrimaryMarker]>, RecordsError> {
        let versions: Vec<_> = marker_files(vault.state_directory)?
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
                let settled = declared.copy
                    || matches!(declared.declaration, Declaration::Unusable(_))
                    || (declared.id.is_some() && !declared.marked_copy);
                if settled || watched.seen[0].is_none() || !concern.touches(base, declared) {
                    return None;
                }
                if self.answered_by_a_narrower_base(concern, base, declared) {
                    return None;
                }
                Some(Candidate {
                    base: base.clone(),
                    copy_of: declared.id.clone(),
                })
            })
            .collect()
    }

    /// Whether the question is about a path that a base of a narrower folder, naming its database, answers for.
    fn answered_by_a_narrower_base(&self, concern: Concern<'_>, base: &str, declared: &Declared) -> bool {
        let Concern::Path(path) = concern else {
            return false;
        };
        if path == base || path == sidecar_of(base) {
            return false;
        }
        let depth = declared.folder.as_ref().map_or(0, |folder| folder.path.len());
        self.bases.values().any(|watched| {
            watched.declared.as_ref().is_some_and(|other| {
                matches!(other.declaration, Declaration::Sqlite(_))
                    && other.id.is_some()
                    && !other.marked_copy
                    && other
                        .folder
                        .as_ref()
                        .is_some_and(|folder| folder.path.len() > depth && folder.holds(path))
            })
        })
    }

    fn held_by_another(&self, base: &str, id: &DatabaseId) -> bool {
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

    fn folder_of(&self, base: &str) -> Option<&str> {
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

/// The marked databases that count for the candidate and cannot be used, each with the code of why. One that can be
/// read says for itself what it is.
fn unusable(
    vault: DeclaringVault<'_>,
    candidate: &Candidate,
    markers: &[PrimaryMarker],
    unread: &BTreeMap<DatabaseId, &'static str>,
) -> Vec<(DatabaseId, &'static str)> {
    let has_sidecar = vault.root.path().join(sidecar_of(&candidate.base)).is_file();
    let mut beside = None;
    markers
        .iter()
        .filter_map(|marker| {
            let own = marker.base == candidate.base || candidate.copy_of.as_ref() == Some(&marker.id);
            if !own && has_sidecar {
                return None;
            }
            let code = match unread.get(&marker.id) {
                Some(code) => code,
                None => match database_summary(vault.state_directory, &marker.id) {
                    Ok(Some(_)) => return None,
                    Ok(None) => "records/database-missing",
                    Err(error) => error.code(),
                },
            };
            // A base renamed without its sidecar has none, and the one left beside it names the database.
            let named = own
                || beside
                    .get_or_insert_with(|| ids_left_beside(vault, &candidate.base))
                    .contains(&marker.id);
            named.then(|| (marker.id.clone(), code))
        })
        .collect()
}

/// The database ids named by notes in the base's folder of files that have no `.base` file beside them.
fn ids_left_beside(vault: DeclaringVault<'_>, base: &str) -> BTreeSet<DatabaseId> {
    let parent = Path::new(base).parent().and_then(Path::to_str).unwrap_or_default();
    let prefix = if parent.is_empty() {
        String::new()
    } else {
        format!("{parent}/")
    };
    unpaired_notes(&vault.root.path().join(parent))
        .into_iter()
        .filter(|note| !note.contains('/'))
        .filter_map(|note| vault.sidecar_facts(&format!("{prefix}{note}"))?.id().cloned())
        .collect()
}
