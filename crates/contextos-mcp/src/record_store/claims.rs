//! Which base each path and folder belongs to.

use std::sync::Arc;

use contextos_core::{RecordEntry, RecordStanding, VaultPath, VaultRootId};
use contextos_records::DatabaseId;

use super::catalogue::{Catalogue, Concern};
use super::declaration::{Declaration, Declared, Folder, SqliteBase};
use super::error::RecordIssue;
use super::{Governing, VaultRecords, record_name};

/// A base that keeps records, or cannot be served, with the folder it names and the database its sidecar or a marker
/// names.
pub(super) type DeclaredBase = (
    Option<Folder>,
    Result<Arc<SqliteBase>, Arc<RecordIssue>>,
    Option<DatabaseId>,
);

/// The records below a folder, with the base they belong to.
type RecordsOfBase = Option<(Arc<SqliteBase>, Vec<String>)>;

impl VaultRecords {
    /// Every SQLite base of the vault root with the paths of its records, as the bases now stand.
    pub(super) fn every_base(&self, root: VaultRootId) -> Result<Vec<Arc<SqliteBase>>, RecordIssue> {
        let (vault, mut catalogue) = self.catalogue(root)?;
        catalogue.refresh(vault, Concern::Every);
        Ok(catalogue
            .bases()
            .filter_map(|(_, declared)| match &declared.declaration {
                Declaration::Sqlite(base) if !declared.copy => Some(Arc::clone(base)),
                Declaration::Sqlite(_) | Declaration::Copied(_) | Declaration::Notes | Declaration::Unusable(_) => None,
            })
            .collect())
    }

    /// Every base of the vault root that keeps records in SQLite, or declares that it does and cannot be served, with
    /// its folder. A base whose folder another claims too cannot be served.
    pub(super) fn declared_bases(&self, root: VaultRootId) -> Result<Vec<DeclaredBase>, RecordIssue> {
        let (vault, mut catalogue) = self.catalogue(root)?;
        catalogue.refresh(vault, Concern::Every);
        Ok(catalogue
            .bases()
            .filter_map(|(path, declared)| {
                let folder = declared.folder.clone();
                let base = match &declared.declaration {
                    Declaration::Notes | Declaration::Copied(_) => return None,
                    // A copy makes nothing unreadable where the original, or another base, holds the folder.
                    _ if declared.copy => {
                        let held_otherwise = folder.as_ref().is_some_and(|folder| {
                            matches!(
                                deepest(&catalogue, |other| {
                                    other.folder.as_ref().is_some_and(|other| other.covers(&folder.path))
                                }),
                                Some(Ok(Some(_)))
                            )
                        });
                        if held_otherwise {
                            return None;
                        }
                        Err(Arc::new(RecordIssue::DatabaseShared { base: path.to_owned() }))
                    }
                    Declaration::Unusable(issue) => Err(Arc::clone(issue)),
                    Declaration::Sqlite(base) => {
                        let holder = folder.as_ref().and_then(|folder| {
                            deepest(&catalogue, |other| {
                                other.folder.as_ref().is_some_and(|other| other.covers(&folder.path))
                            })
                        });
                        match holder {
                            Some(Err(issue)) => Err(Arc::new(issue)),
                            _ => Ok(Arc::clone(base)),
                        }
                    }
                };
                let id = declared.id.clone().or_else(|| catalogue.marked(path)?.database);
                Some((folder, base, id))
            })
            .collect())
    }

    /// Whether [`Self::governing`] could answer anything but `None` for a file directly in `folder`: whether a base
    /// that keeps records, or cannot be served, names a folder reaching there. The bases are brought up to date as for
    /// each of those files, and everything else that question weighs only takes files away from such a base.
    pub(super) fn any_claim_in(&self, folder: &VaultPath) -> bool {
        let relative = folder.portable_relative();
        // Unable to tell, each file is asked about, and says why.
        let Ok((vault, mut catalogue)) = self.catalogue(folder.root_id()) else {
            return true;
        };
        catalogue.refresh(vault, Concern::Folder(&relative));
        catalogue.bases().any(|(_, declared)| {
            !matches!(declared.declaration, Declaration::Notes | Declaration::Copied(_))
                && declared.folder.as_ref().is_some_and(|folder| folder.covers(&relative))
        })
    }

    /// The records of `base` that are its own to show: not an index, a sidecar, or a path a narrower base holds.
    pub(super) fn entries_of(&self, root: VaultRootId, base: &SqliteBase) -> Result<Vec<RecordEntry>, RecordIssue> {
        let entries = self.with_database(root, base, |records| {
            Ok(records
                .map(|records| records.entries())
                .transpose()?
                .unwrap_or_default())
        });
        // Records that are still notes are listed as the files they are.
        let entries = match entries {
            Err(RecordIssue::ImportIncomplete { .. }) => return Ok(Vec::new()),
            entries => entries?,
        };
        let (_, catalogue) = self.catalogue(root)?;
        Ok(entries
            .into_iter()
            .filter(|entry| shown(&catalogue, base, &entry.path))
            .map(|entry| RecordEntry {
                path: entry.path,
                size: entry.size,
                created: entry.created,
                modified: entry.modified,
                revision: entry.revision,
                content_hash: entry.content_hash,
            })
            .collect())
    }

    /// How the records that are listed stand to `relative`, asking only the bases whose folder has a bearing on it.
    /// As in a listing, a base that cannot be read is left out.
    pub(super) fn standing_at(&self, root: VaultRootId, relative: &str) -> Result<RecordStanding, RecordIssue> {
        let within = |folder: &str, path: &str| {
            folder.is_empty() || path.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'))
        };
        let mut standing = RecordStanding::default();
        for (folder, declaration, _) in self.declared_bases(root)? {
            let bears = folder.as_ref().is_none_or(|folder| {
                folder.path == relative || within(&folder.path, relative) || within(relative, &folder.path)
            });
            if !bears {
                continue;
            }
            let paths = match declaration {
                Ok(base) => self
                    .with_database(root, &base, |records| {
                        Ok(records
                            .map(|records| records.paths_around(relative))
                            .transpose()?
                            .unwrap_or_default())
                    })
                    .map(|paths| (base, paths)),
                Err(issue) => Err(RecordIssue::Held(issue)),
            };
            let (base, paths) = match paths {
                Ok(found) => found,
                // Records that are still notes are the files they are.
                Err(RecordIssue::ImportIncomplete { .. }) => continue,
                Err(issue) => {
                    tracing::warn!(code = issue.code(), "the records of a base could not be looked at");
                    continue;
                }
            };
            let (_, catalogue) = self.catalogue(root)?;
            standing = paths
                .iter()
                .filter(|path| shown(&catalogue, &base, path))
                .fold(standing, |standing, path| standing.including(path, relative));
        }
        Ok(standing)
    }

    /// The records below the folder at `folder`, which must all belong to one base.
    pub(super) fn below(&self, folder: &VaultPath) -> Result<RecordsOfBase, RecordIssue> {
        let root = folder.root_id();
        let prefix = format!("{}/", folder.portable_relative());
        let mut found = None;
        for base in self.every_base(root)? {
            let paths: Vec<String> = self
                .entries_of(root, &base)?
                .into_iter()
                .map(|entry| entry.path)
                .filter(|path| path.starts_with(&prefix))
                .collect();
            if paths.is_empty() {
                continue;
            }
            if found.replace((base, paths)).is_some() {
                return Err(RecordIssue::FolderSpansBases {
                    folder: folder.portable_relative(),
                });
            }
        }
        Ok(found)
    }

    /// The base at `relative`, when it keeps its records in SQLite and is not a copy of another.
    pub(super) fn sqlite_at(&self, root: VaultRootId, relative: &str) -> Result<Governing, RecordIssue> {
        let (vault, mut catalogue) = self.catalogue(root)?;
        catalogue.watch(relative);
        catalogue.refresh(vault, Concern::Path(relative));
        Ok(catalogue
            .bases()
            .find(|(path, _)| *path == relative)
            .and_then(|(_, declared)| match &declared.declaration {
                Declaration::Sqlite(sqlite) if !declared.copy => Some(Arc::clone(sqlite)),
                _ => None,
            }))
    }

    /// Refuses a base whose folder another base claims as strongly, or a copy.
    pub(super) fn sole_holder(&self, root: VaultRootId, base: &SqliteBase) -> Result<(), RecordIssue> {
        let (vault, mut catalogue) = self.catalogue(root)?;
        catalogue.refresh(vault, Concern::Every);
        let holder = deepest(&catalogue, |declared| {
            declared
                .folder
                .as_ref()
                .is_some_and(|folder| folder.covers(&base.folder.path))
        });
        let own = catalogue.marked(&base.base).map(|marked| marked.issue);
        match holder {
            // The refusal of this very base, which a rebuild is there to lift.
            Some(Err(RecordIssue::Held(issue))) if own.is_some_and(|own| Arc::ptr_eq(&own, &issue)) => Ok(()),
            holder => holder.transpose().map(|_| ()),
        }
    }
}

/// Whether the record at `path` in the database of `base` is the base's own to show.
fn shown(catalogue: &Catalogue, base: &SqliteBase, path: &str) -> bool {
    record_name(path)
        && !catalogue.is_sidecar(path)
        && deepest(catalogue, |declared| {
            declared.folder.as_ref().is_some_and(|folder| folder.holds(path))
        })
        .is_some_and(|holder| matches!(holder, Ok(Some(holder)) if holder.base == base.base))
}

/// The base of the narrowest folder among those `applies` selects, when it is one that keeps records in SQLite or
/// cannot be served. A base of notes claims nothing, so it narrows nothing. At one depth a stranded sidecar comes
/// before a base, and a base before a copy of one.
pub(super) fn deepest(
    catalogue: &Catalogue,
    applies: impl Fn(&Declared) -> bool,
) -> Option<Result<Governing, RecordIssue>> {
    let mut narrowest: Option<(Claim, &str, &Declared)> = None;
    let mut shared = None;
    for (base, declared) in catalogue.bases() {
        if matches!(declared.declaration, Declaration::Notes | Declaration::Copied(_)) || !applies(declared) {
            continue;
        }
        let Some(folder) = declared.folder.as_ref() else {
            continue;
        };
        let claim = Claim {
            depth: folder.path.len(),
            standing: Standing::from(declared),
        };
        match narrowest {
            Some((strongest, _, _)) if claim < strongest => {}
            Some((strongest, other, _)) if claim == strongest => shared = Some((other, base)),
            _ => {
                narrowest = Some((claim, base, declared));
                shared = None;
            }
        }
    }
    let (claim, base, declared) = narrowest?;
    if claim.standing == Standing::Copy {
        return Some(Err(RecordIssue::DatabaseShared { base: base.to_owned() }));
    }
    Some(match (shared, &declared.declaration) {
        (Some((base, other)), _) => Err(RecordIssue::FolderShared {
            base: base.to_owned(),
            other: other.to_owned(),
        }),
        (None, Declaration::Unusable(issue)) => Err(RecordIssue::Held(Arc::clone(issue))),
        (None, Declaration::Sqlite(sqlite)) => Ok(Some(Arc::clone(sqlite))),
        (None, Declaration::Notes | Declaration::Copied(_)) => Ok(None),
    })
}

/// How strong a base's claim to a folder is: the narrower folder first, then what kind of claimant it is.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Claim {
    depth: usize,
    standing: Standing,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Standing {
    Copy,
    Base,
    Stranded,
}

impl From<&Declared> for Standing {
    fn from(declared: &Declared) -> Self {
        let stranded = matches!(&declared.declaration, Declaration::Unusable(issue)
            if matches!(issue.as_ref(), RecordIssue::SidecarStranded { .. }));
        if stranded {
            Self::Stranded
        } else if declared.copy {
            Self::Copy
        } else {
            Self::Base
        }
    }
}

#[cfg(test)]
#[path = "claims_test.rs"]
mod tests;
