//! What is wrong with a vault's record databases, judged without writing anything: which base each belongs to, whether
//! it can be read, and what stands between a base and its records.

use std::collections::BTreeSet;
use std::sync::Arc;

use contextos_core::VaultRootId;
use contextos_records::{
    DatabaseCondition, DatabaseId, DatabaseRole, PrimaryMarker, database_ids, inspect_database, primaries,
};

use super::VaultRecords;
use super::catalogue::{Concern, MarkedBase};
use super::declaration::{Declaration, DeclaringVault, SqliteBase};
use super::discovery::exists_exactly;
use super::error::{RecordIssue, Unfit};

/// How a primary database is lost.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Loss {
    Missing,
    Damaged,
}

/// A base's primary database that is gone or damaged, with what its notes could give back.
#[derive(Debug)]
pub(crate) struct Lost {
    pub(crate) loss: Loss,
    /// How many notes its folder holds, fit or not.
    pub(crate) notes: usize,
    pub(crate) unfit: Unfit,
    /// Whether the base has been writing a note for each record.
    pub(crate) writes_notes: bool,
}

/// One thing wrong with a record database, or with a base that keeps records.
#[derive(Debug)]
pub(crate) enum DatabaseFinding {
    Lost {
        base: String,
        lost: Lost,
    },
    /// The database cannot be used for now, or at all, but is not lost.
    Unusable {
        base: String,
        condition: DatabaseCondition,
    },
    Shared {
        base: String,
    },
    Stranded {
        sidecar: String,
    },
    Unnamed {
        issue: Arc<RecordIssue>,
    },
    Ambiguous {
        base: String,
    },
    /// A base refused because of a marker, that no rebuild can be offered for as it stands.
    Refused {
        base: String,
        issue: Arc<RecordIssue>,
    },
    FolderChanged {
        base: String,
        folder: String,
    },
    ImportIncomplete {
        base: String,
        unfit: Unfit,
    },
    /// A database whose marker names a base that is no longer in the vault, and that no base names.
    Orphaned {
        database: DatabaseId,
        gone: String,
        condition: DatabaseCondition,
    },
    /// A database that no base names.
    Unused {
        database: DatabaseId,
        condition: DatabaseCondition,
    },
}

/// The record databases of one vault.
#[derive(Debug, Default)]
pub(crate) struct DatabaseReport {
    pub(crate) findings: Vec<DatabaseFinding>,
    /// How many bases have a database with nothing wrong with it.
    pub(crate) sound: usize,
}

/// What the check of every database starts from: each base as declared.
struct Entry {
    base: String,
    declaration: Declaration,
    id: Option<DatabaseId>,
    copy: bool,
    /// What a marker holds against the base.
    marked: Option<MarkedBase>,
}

/// The databases in the state directory, or none when it cannot be listed.
fn listed(state_directory: &std::path::Path) -> BTreeSet<DatabaseId> {
    database_ids(state_directory).unwrap_or_else(|error| {
        tracing::warn!(kind = %error.kind(), "the record databases could not be listed");
        BTreeSet::default()
    })
}

/// The markers left with their base gone, other than those of the databases already told of.
fn orphans(
    vault: DeclaringVault<'_>,
    state_directory: &std::path::Path,
    told: &BTreeSet<DatabaseId>,
) -> Result<Vec<DatabaseFinding>, RecordIssue> {
    let mut findings = Vec::new();
    for PrimaryMarker { id, owner } in primaries(state_directory).map_err(RecordIssue::from)? {
        if told.contains(&id) || exists_exactly(vault.root.path(), &owner.base) {
            continue;
        }
        let condition = inspect_database(state_directory, &id);
        // A copy holds nothing its notes do not, and is no more than unused.
        if matches!(&condition, DatabaseCondition::Sound(summary) if summary.role == DatabaseRole::Secondary) {
            continue;
        }
        findings.push(DatabaseFinding::Orphaned {
            database: id,
            gone: owner.base,
            condition,
        });
    }
    Ok(findings)
}

impl VaultRecords {
    /// Looks at every base of the vault and every database of its state directory.
    ///
    /// # Errors
    ///
    /// Returns why the vault's bases or notes could not be looked at.
    pub(crate) fn database_report(&self, root: VaultRootId) -> Result<DatabaseReport, RecordIssue> {
        let (entries, state_directory): (Vec<Entry>, _) = {
            let (vault, mut catalogue) = self.catalogue(root)?;
            catalogue.refresh(vault, Concern::Every);
            let entries = catalogue
                .bases()
                .map(|(base, declared)| Entry {
                    base: base.to_owned(),
                    declaration: declared.declaration.clone(),
                    id: declared.id.clone(),
                    copy: declared.copy,
                    marked: catalogue.marked(base),
                })
                .collect();
            (entries, vault.state_directory.to_path_buf())
        };
        let (vault, _) = self.vault(root).ok_or_else(|| RecordIssue::UnreadableDeclaration {
            base: "a vault that is not configured".to_owned(),
        })?;
        let mut report = DatabaseReport::default();
        let mut named = BTreeSet::new();
        // Databases already told of with their marker, or held by a base.
        let mut told = BTreeSet::new();
        // Bases whose databases are spoken for although no sidecar names them.
        let mut claiming = BTreeSet::new();
        for Entry {
            base,
            declaration,
            id,
            copy,
            marked,
        } in entries
        {
            told.extend(id.clone());
            named.extend(id);
            if let Some(marked) = marked {
                if matches!(marked.issue.as_ref(), RecordIssue::Orphaned { readable: true, .. }) {
                    told.extend(marked.database.clone());
                }
                named.extend(marked.database.clone());
                claiming.insert(base.clone());
                report
                    .findings
                    .push(self.marked_finding(root, base, marked, &state_directory)?);
                continue;
            }
            match declaration {
                _ if copy => report.findings.push(DatabaseFinding::Shared { base }),
                Declaration::Notes => {}
                Declaration::Copied(_) => {
                    named.extend(vault.databases_owned_by(&base));
                }
                Declaration::Unusable(issue) => {
                    claiming.insert(base.clone());
                    match issue.as_ref() {
                        RecordIssue::SidecarStranded { sidecar } => report.findings.push(DatabaseFinding::Stranded {
                            sidecar: sidecar.clone(),
                        }),
                        RecordIssue::DatabaseUnnamed { .. } => {
                            report.findings.push(DatabaseFinding::Unnamed {
                                issue: Arc::clone(&issue),
                            });
                        }
                        RecordIssue::FolderChanged { folder, .. } => {
                            report.findings.push(DatabaseFinding::FolderChanged {
                                base,
                                folder: folder.clone(),
                            });
                        }
                        _ => {}
                    }
                }
                Declaration::Sqlite(sqlite) => {
                    claiming.insert(base);
                    match self.database_finding(root, &sqlite, &state_directory)? {
                        Ok(true) => report.sound = report.sound.saturating_add(1),
                        Ok(false) => {}
                        Err(finding) => report.findings.push(finding),
                    }
                }
            }
        }
        let databases = listed(&state_directory);
        for finding in orphans(vault, &state_directory, &told)? {
            if let DatabaseFinding::Orphaned { database, .. } = &finding {
                named.insert(database.clone());
            }
            report.findings.push(finding);
        }
        for database in databases.difference(&named) {
            let condition = inspect_database(&state_directory, database);
            let claimed =
                matches!(&condition, DatabaseCondition::Sound(summary) if claiming.contains(&summary.owner.base));
            if !claimed {
                report.findings.push(DatabaseFinding::Unused {
                    database: database.clone(),
                    condition,
                });
            }
        }
        Ok(report)
    }

    /// What is wrong with the database of a base that keeps its records in SQLite, or whether it has a sound one.
    fn database_finding(
        &self,
        root: VaultRootId,
        sqlite: &Arc<SqliteBase>,
        state_directory: &std::path::Path,
    ) -> Result<Result<bool, DatabaseFinding>, RecordIssue> {
        let base = sqlite.base.clone();
        let id = match &sqlite.id {
            Some(id) => Some(id.clone()),
            None => match self.adoptable(root, &base) {
                Err(RecordIssue::DatabaseAmbiguous { .. }) => {
                    return Ok(Err(DatabaseFinding::Ambiguous { base }));
                }
                adoptable => adoptable?,
            },
        };
        let unpromoted = |base| -> Result<Result<bool, DatabaseFinding>, RecordIssue> {
            let unfit = self.scan(root, sqlite)?.unfit;
            Ok(Err(DatabaseFinding::ImportIncomplete { base, unfit }))
        };
        let Some(id) = id else {
            return if sqlite.assigned || self.has_notes(root, sqlite) {
                unpromoted(base)
            } else {
                Ok(Ok(false))
            };
        };
        let loss = match inspect_database(state_directory, &id) {
            DatabaseCondition::Sound(summary) if summary.role == DatabaseRole::Secondary => return unpromoted(base),
            DatabaseCondition::Sound(_) => return Ok(Ok(true)),
            // A copy that is gone is built again from the notes, which still hold the records.
            DatabaseCondition::Missing if sqlite.marked_copy => return unpromoted(base),
            DatabaseCondition::Missing => Loss::Missing,
            DatabaseCondition::Damaged if !sqlite.marked_copy => Loss::Damaged,
            condition => return Ok(Err(DatabaseFinding::Unusable { base, condition })),
        };
        Ok(Err(self.lost(root, sqlite, loss)?))
    }

    /// The finding of a lost database, with what its base's notes could give back.
    fn lost(&self, root: VaultRootId, sqlite: &SqliteBase, loss: Loss) -> Result<DatabaseFinding, RecordIssue> {
        let scanned = self.scan(root, sqlite)?;
        Ok(DatabaseFinding::Lost {
            base: sqlite.base.clone(),
            lost: Lost {
                loss,
                notes: scanned.fit.len().saturating_add(scanned.unfit.0.len()),
                unfit: scanned.unfit,
                writes_notes: sqlite.notes,
            },
        })
    }

    fn marked_finding(
        &self,
        root: VaultRootId,
        base: String,
        marked: MarkedBase,
        state_directory: &std::path::Path,
    ) -> Result<DatabaseFinding, RecordIssue> {
        match marked.issue.as_ref() {
            RecordIssue::DatabaseUnnamed { .. } | RecordIssue::Orphaned { readable: true, .. } => {
                return Ok(DatabaseFinding::Unnamed { issue: marked.issue });
            }
            RecordIssue::DatabaseAmbiguous { .. } => return Ok(DatabaseFinding::Ambiguous { base }),
            _ => {}
        }
        let Some((database, sqlite)) = marked.database.zip(marked.sqlite) else {
            return Ok(DatabaseFinding::Refused {
                base,
                issue: marked.issue,
            });
        };
        Ok(match inspect_database(state_directory, &database) {
            DatabaseCondition::Missing => self.lost(root, &sqlite, Loss::Missing)?,
            DatabaseCondition::Damaged => self.lost(root, &sqlite, Loss::Damaged)?,
            condition => DatabaseFinding::Unusable { base, condition },
        })
    }
}
