//! What is wrong with a vault's record database, judged without writing anything: whether it can be read, which bases
//! it holds, and what stands between a base and its records.

use std::collections::BTreeMap;
use std::sync::Arc;

use contextos_core::VaultRootId;
use contextos_records::{BaseRole, DatabaseCondition, inspect_database, survey_damaged};

use super::VaultRecords;
use super::catalogue::Concern;
use super::claims::declared_in;
use super::database::Database;
use super::declaration::{BaseDefinition, Declaration, DeclaringVault, SqliteBase, Storage, sidecar_of};
use super::discovery::{Presence, Search, presence, search, unpaired_among};
use super::error::{RecordIssue, Unfit};
use super::ownership::Register;
use super::recovery::{own_row, whole};

/// How a base's records are lost.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Loss {
    /// There is no database.
    Missing,
    Damaged,
    /// The database is there and does not have the base.
    Absent,
}

/// A base whose records are lost, with what its notes could give back.
#[derive(Debug)]
pub(crate) struct Lost {
    pub(crate) loss: Loss,
    /// How many notes its folder holds, fit or not.
    pub(crate) notes: usize,
    pub(crate) unfit: Unfit,
    /// Whether the base has been writing a note for each record.
    pub(crate) writes_notes: bool,
    /// Whether the damaged database still gives up every record of the base, so that a rebuild needs no note.
    pub(crate) whole: bool,
}

/// One thing wrong with the database, or with a base that keeps records.
#[derive(Debug)]
pub(crate) enum DatabaseFinding {
    Lost {
        base: String,
        lost: Lost,
    },
    /// The database cannot be used for now, or at all, but is not lost.
    Unusable {
        base: String,
        issue: Arc<RecordIssue>,
        /// Whether the database file holds nothing at all.
        empty: bool,
    },
    /// A base refused for something that is wrong with its own files or columns, not with the database.
    Refused {
        base: String,
        issue: Arc<RecordIssue>,
    },
    /// The default folder of the database may not be used.
    Misplaced {
        base: String,
        issue: Arc<RecordIssue>,
    },
    Copied {
        base: String,
    },
    Stranded {
        sidecar: String,
    },
    /// There is no database, and a sidecar left behind could not be looked for everywhere.
    Unsearched {
        unsearched: String,
    },
    Unnamed {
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
    /// A row for a base that is no longer in the vault, and that no base names.
    Unused {
        base: String,
        id: String,
        /// Whether it holds the only full copy of records.
        holds_records: bool,
    },
}

/// The record database of one vault.
#[derive(Debug, Default)]
pub(crate) struct DatabaseReport {
    pub(crate) findings: Vec<DatabaseFinding>,
    /// How many bases have their records in the database with nothing wrong.
    pub(crate) sound: usize,
}

/// What the check of each base starts from.
struct Entry {
    base: String,
    declaration: Declaration,
    /// What the files of a base that declares SQLite its primary store say, when they can be used.
    definition: Option<Arc<BaseDefinition>>,
    /// Why a base whose own files are in order is refused all the same, as when another claims its folder.
    barred: Option<Arc<RecordIssue>>,
}

impl VaultRecords {
    /// Looks at every base of the vault and at its database.
    ///
    /// # Errors
    ///
    /// Returns why the vault's bases or notes could not be looked at.
    pub(crate) fn database_report(&self, root: VaultRootId) -> Result<DatabaseReport, RecordIssue> {
        let (entries, register, held) = self.entries(root)?;
        let (vault, _) = self.vault(root).ok_or_else(|| RecordIssue::UnreadableDeclaration {
            base: "a vault that is not configured".to_owned(),
        })?;
        let mut report = DatabaseReport::default();
        // A damaged page may not be met by any question asked here, so the file is checked as a whole.
        let damaged = self
            .vault(root)
            .and_then(|(_, vault)| vault.database.directory())
            .is_some_and(|directory| inspect_database(directory) == DatabaseCondition::Damaged);
        if damaged {
            report.findings = self.damaged(root, &entries)?;
            return Ok(report);
        }
        let mut unnamed = Vec::new();
        for entry in entries {
            match &entry.declaration {
                Declaration::Notes | Declaration::Copied(_) => {}
                Declaration::Sqlite(sqlite) => match self.kept(root, &entry, sqlite)? {
                    Some(finding) => report.findings.push(finding),
                    None if sqlite.row.is_some() => report.sound = report.sound.saturating_add(1),
                    None => {}
                },
                Declaration::Unusable(issue) => {
                    if let RecordIssue::BaseUnnamed { ids, .. } = issue.as_ref() {
                        unnamed.extend(ids.clone());
                    }
                    report.findings.push(self.refused(root, &entry, issue)?);
                }
            }
        }
        match &register {
            Register::Rows(rows) => {
                report.findings.extend(
                    rows.iter()
                        .filter(|row| {
                            let id = row.id.as_ref().to_owned();
                            !held.contains(&id)
                                && !unnamed.contains(&id)
                                && presence(vault.root.path(), &row.location.path) == Presence::Gone
                        })
                        .map(|row| DatabaseFinding::Unused {
                            base: row.location.path.clone(),
                            id: row.id.as_ref().to_owned(),
                            holds_records: row.role == BaseRole::Primary && self.holds_records(root, &row.id),
                        }),
                );
            }
            // With no database, a sidecar whose base was renamed is all that shows its records are gone.
            Register::Absent => report.findings.extend(stranded(vault)),
            Register::Unusable(_) => {}
        }
        Ok(report)
    }

    /// Every base as it stands, with the register it was judged against and the ids the bases hold.
    fn entries(&self, root: VaultRootId) -> Result<(Vec<Entry>, Register, Vec<String>), RecordIssue> {
        let (register, catalogue) = self.judged(root, Concern::Every)?;
        let mut barred: BTreeMap<String, Arc<RecordIssue>> = declared_in(&catalogue)
            .into_iter()
            .filter_map(|(base, _, declared)| Some((base, declared.err()?)))
            .collect();
        let entries = catalogue
            .bases()
            .map(|(base, declared)| Entry {
                base: base.to_owned(),
                declaration: declared.declaration.clone(),
                definition: catalogue.stated(base).and_then(|stated| match &stated.storage {
                    Storage::Primary(Ok(definition)) => Some(Arc::clone(definition)),
                    _ => None,
                }),
                barred: barred.remove(base),
            })
            .collect();
        let held = catalogue
            .bases()
            .filter_map(|(base, declared)| {
                let stated = catalogue.stated(base).and_then(|stated| stated.id.valid());
                stated.or_else(|| declared.row.as_ref().map(|row| &row.id))
            })
            .map(|id| id.as_ref().to_owned())
            .collect();
        Ok((entries, register, held))
    }

    /// The findings of a vault whose database is damaged: every base that kept records there, and every base that is
    /// refused for its own files.
    fn damaged(&self, root: VaultRootId, entries: &[Entry]) -> Result<Vec<DatabaseFinding>, RecordIssue> {
        let mut findings = Vec::new();
        let salvage = self
            .vault(root)
            .and_then(|(_, vault)| vault.database.directory())
            .and_then(|directory| {
                survey_damaged(directory, |_| true)
                    .inspect_err(|error| tracing::warn!(code = error.code(), "a damaged database was not surveyed"))
                    .ok()
            });
        let holders = self.holders(root)?;
        for definition in entries.iter().filter_map(|entry| entry.definition.as_ref()) {
            let mut finding = self.lost(root, definition, Loss::Damaged)?;
            if let DatabaseFinding::Lost { lost, .. } = &mut finding {
                lost.whole = salvage
                    .as_ref()
                    .and_then(|salvage| own_row(salvage, definition, &holders))
                    .is_some_and(whole);
            }
            findings.push(finding);
        }
        // What is wrong with a base's own files stays wrong whatever becomes of the database.
        for entry in entries.iter().filter(|entry| entry.definition.is_none()) {
            if let Declaration::Unusable(issue) = &entry.declaration
                && !matches!(issue.as_ref(), RecordIssue::Unavailable { .. })
            {
                findings.push(self.refused(root, entry, issue)?);
            }
        }
        Ok(findings)
    }

    /// What is wrong with a base that declares SQLite its primary store and whose own files are in order.
    fn kept(
        &self,
        root: VaultRootId,
        entry: &Entry,
        sqlite: &SqliteBase,
    ) -> Result<Option<DatabaseFinding>, RecordIssue> {
        let base = entry.base.clone();
        if let Some(issue) = &entry.barred {
            let issue = Arc::clone(issue);
            return Ok(Some(DatabaseFinding::Refused { base, issue }));
        }
        Ok(match sqlite.row.as_ref().map(|row| row.role) {
            // Asked for as a read would, which is where a changed column is met.
            Some(BaseRole::Primary) => match self.with_database(root, sqlite, |_| Ok(())) {
                Ok(()) => None,
                Err(issue) => Some(self.unreadable(root, base, Arc::new(issue))),
            },
            Some(BaseRole::Copy) => Some(self.unpromoted(root, sqlite)?),
            None if sqlite.assigned || self.has_notes(root, sqlite) => Some(self.unpromoted(root, sqlite)?),
            None => None,
        })
    }

    fn unpromoted(&self, root: VaultRootId, sqlite: &SqliteBase) -> Result<DatabaseFinding, RecordIssue> {
        Ok(DatabaseFinding::ImportIncomplete {
            base: sqlite.base.clone(),
            unfit: self.scan(root, sqlite)?.unfit,
        })
    }

    /// The finding of a base whose records could not be asked for.
    fn unreadable(&self, root: VaultRootId, base: String, issue: Arc<RecordIssue>) -> DatabaseFinding {
        if issue.code().starts_with("records/database-") {
            self.unusable(root, base, issue)
        } else {
            DatabaseFinding::Refused { base, issue }
        }
    }

    /// The finding of a base that is refused.
    fn refused(
        &self,
        root: VaultRootId,
        entry: &Entry,
        issue: &Arc<RecordIssue>,
    ) -> Result<DatabaseFinding, RecordIssue> {
        let base = entry.base.clone();
        let issue = Arc::clone(issue);
        Ok(match issue.as_ref() {
            RecordIssue::Unavailable { code, .. } => {
                let loss = match *code {
                    "records/database-missing" => Some(Loss::Missing),
                    "records/database-damaged" => Some(Loss::Damaged),
                    _ => None,
                };
                match loss.zip(entry.definition.as_ref()) {
                    Some((loss, definition)) => self.lost(root, definition, loss)?,
                    None => self.unusable(root, base, issue),
                }
            }
            RecordIssue::BaseMissing { .. } => match entry.definition.as_ref() {
                Some(definition) => self.lost(root, definition, Loss::Absent)?,
                None => self.unusable(root, base, issue),
            },
            RecordIssue::DirectoryInState { .. } => DatabaseFinding::Misplaced { base, issue },
            RecordIssue::BaseCopied { .. } => DatabaseFinding::Copied { base },
            RecordIssue::SidecarStranded { sidecar } => DatabaseFinding::Stranded {
                sidecar: sidecar.clone(),
            },
            RecordIssue::BaseUnnamed { .. } | RecordIssue::PrimaryChanged { .. } => DatabaseFinding::Unnamed { issue },
            RecordIssue::FolderChanged { folder, .. } => DatabaseFinding::FolderChanged {
                base,
                folder: folder.clone(),
            },
            _ => DatabaseFinding::Refused { base, issue },
        })
    }

    /// The finding of a base whose database cannot be used and is not lost.
    fn unusable(&self, root: VaultRootId, base: String, issue: Arc<RecordIssue>) -> DatabaseFinding {
        let empty = self
            .database(root, &base)
            .ok()
            .and_then(Database::directory)
            .is_some_and(|directory| inspect_database(directory) == DatabaseCondition::Empty);
        DatabaseFinding::Unusable { base, issue, empty }
    }

    /// The finding of a base whose records are lost, with what its notes could give back.
    fn lost(
        &self,
        root: VaultRootId,
        definition: &Arc<BaseDefinition>,
        loss: Loss,
    ) -> Result<DatabaseFinding, RecordIssue> {
        let sqlite = SqliteBase {
            definition: Arc::clone(definition),
            row: None,
        };
        let scanned = self.scan(root, &sqlite)?;
        Ok(DatabaseFinding::Lost {
            base: sqlite.base.clone(),
            lost: Lost {
                loss,
                notes: scanned.fit.len().saturating_add(scanned.unfit.0.len()),
                unfit: scanned.unfit,
                writes_notes: sqlite.notes,
                whole: false,
            },
        })
    }
}

/// The sidecars declaring SQLite their primary store that have an id and no `.base` file beside them, and where
/// one could not be looked for.
fn stranded(vault: DeclaringVault<'_>) -> Vec<DatabaseFinding> {
    let Search { files, unsearched } = search(vault.root.path());
    unpaired_among(vault.root.path(), files)
        .into_iter()
        .filter(|note| {
            sidecar_of(note) == *note
                && vault
                    .sidecar_facts(note)
                    .is_some_and(|facts| facts.is_sqlite() && facts.id().is_some())
        })
        .map(|sidecar| DatabaseFinding::Stranded { sidecar })
        .chain(unsearched.map(|unsearched| DatabaseFinding::Unsearched { unsearched }))
        .collect()
}
