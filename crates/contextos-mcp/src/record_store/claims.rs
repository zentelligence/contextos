//! Which base each path and folder belongs to.

use std::sync::Arc;

use contextos_core::{RecordEntry, VaultPath, VaultRootId};

use super::catalogue::{Catalogue, Concern};
use super::declaration::{Declaration, Declared, Folder, SqliteBase};
use super::error::RecordIssue;
use super::{Governing, VaultRecords, record_name};

/// A base that keeps records, or cannot be served, with the folder it names.
pub(super) type DeclaredBase = (Option<Folder>, Result<Arc<SqliteBase>, Arc<RecordIssue>>);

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
                Some((folder, base))
            })
            .collect())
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
            .filter(|entry| {
                record_name(&entry.path)
                    && !catalogue.is_sidecar(&entry.path)
                    && deepest(&catalogue, |declared| {
                        declared.folder.as_ref().is_some_and(|folder| folder.holds(&entry.path))
                    })
                    .is_some_and(|holder| matches!(holder, Ok(Some(holder)) if holder.base == base.base))
            })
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
        deepest(&catalogue, |declared| {
            declared
                .folder
                .as_ref()
                .is_some_and(|folder| folder.covers(&base.folder.path))
        })
        .transpose()
        .map(|_| ())
    }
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
