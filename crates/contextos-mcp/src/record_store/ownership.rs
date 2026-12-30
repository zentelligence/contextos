//! Which row of a vault's database each base owns. The register in that database is the one place that says so: a base
//! is matched by the id its sidecar holds, or by its path when the sidecar holds none, and where two answers are
//! possible it is refused rather than one being chosen.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use contextos_records::{BaseId, BaseRole, Holdings, RecordsError, RegisteredBase};

use super::declaration::{BaseDefinition, Declaration, DeclaringVault, Folder, SqliteBase, Stated, Storage};
use super::discovery::exists_exactly;
use super::error::RecordIssue;

/// What the vault's database holds by way of a register, read once for each refresh of the catalogue.
#[derive(Clone, Debug)]
pub(super) enum Register {
    /// There is no database.
    Absent,
    Rows(Arc<[RegisteredBase]>),
    /// There is one, or ought to be somewhere, and it cannot be used.
    Unusable(Arc<Unusable>),
}

/// Why the database cannot be used, which each base refused for it says with its own name.
#[derive(Debug)]
pub(super) enum Unusable {
    Database(RecordsError),
    /// The default folder of the database lies inside a state directory, which may be deleted at any time.
    InState,
}

impl Unusable {
    /// The refusal of `base`.
    pub(super) fn refusing(&self, base: &str) -> RecordIssue {
        let base = base.to_owned();
        match self {
            Self::Database(source) => RecordIssue::Unavailable {
                base,
                code: source.code(),
                remediation: source.remediation(),
                why: source.to_string(),
            },
            Self::InState => RecordIssue::DirectoryInState { base },
        }
    }
}

/// One base as it stands: what its files say, judged against the register.
#[derive(Clone, Debug)]
pub(super) struct Declared {
    pub(super) declaration: Declaration,
    pub(super) folder: Option<Folder>,
    /// The template's vault-relative path, when one was resolved.
    pub(super) template: Option<String>,
    /// The row of the register that is this base's own.
    pub(super) row: Option<RegisteredBase>,
    /// Whether another base holds the row the sidecar names, so that this one is a copy of it.
    pub(super) copy: bool,
}

/// Judges the bases of one vault.
pub(super) struct Judge<'a> {
    pub(super) vault: DeclaringVault<'a>,
    pub(super) register: &'a Register,
    /// Every base there is, by the path of its `.base` file.
    pub(super) bases: BTreeMap<&'a str, &'a Stated>,
    /// The paths of every record of a row, or why they cannot be read.
    pub(super) record_paths: &'a dyn Fn(&BaseId) -> Result<Vec<String>, RecordIssue>,
    /// What a row holds, asked only where a refusal turns on it.
    pub(super) holdings: &'a dyn Fn(&BaseId) -> Holdings,
    /// The ids held by a sidecar that has no `.base` file beside it.
    pub(super) stranded: BTreeSet<&'a BaseId>,
}

impl Judge<'_> {
    pub(super) fn judge(&self) -> BTreeMap<String, Declared> {
        let lost = self.lost();
        self.bases
            .iter()
            .map(|(base, stated)| ((*base).to_owned(), self.declared(base, stated, lost)))
            .collect()
    }

    /// Whether an absent database is a lost one: some base's records were kept in it.
    fn lost(&self) -> bool {
        self.bases
            .values()
            .any(|stated| stated.is_primary() && stated.id != super::declaration::HeldId::Absent)
    }

    fn rows(&self) -> &[RegisteredBase] {
        match self.register {
            Register::Rows(rows) => rows,
            Register::Absent | Register::Unusable(_) => &[],
        }
    }

    fn row_with_id(&self, id: &BaseId) -> Option<&RegisteredBase> {
        self.rows().iter().find(|row| row.id == *id)
    }

    fn row_at(&self, base: &str) -> Option<&RegisteredBase> {
        self.rows().iter().find(|row| row.location.path == base)
    }

    /// The id of the row recorded at `base` that no base's sidecar holds.
    fn unheld_at(&self, base: &str) -> Option<String> {
        self.row_at(base)
            .filter(|row| self.holders(&row.id).next().is_none())
            .map(|row| row.id.as_ref().to_owned())
    }

    /// The bases whose sidecar holds `id`.
    fn holders<'b>(&'b self, id: &'b BaseId) -> impl Iterator<Item = &'b str> {
        self.bases
            .iter()
            .filter(move |(_, stated)| stated.id.valid() == Some(id))
            .map(|(base, _)| *base)
    }

    /// Whether another base has the better claim to the row `id` than the base at `base`: the row's own path first,
    /// and where no base there holds it, none of several.
    fn is_copy(&self, base: &str, row: &RegisteredBase) -> bool {
        let recorded = row.location.path.as_str();
        recorded != base
            && (self.holders(&row.id).any(|holder| holder == recorded) || self.holders(&row.id).nth(1).is_some())
    }

    /// The rows of bases that have gone whose records could lie in the folder of this base, or its own in theirs.
    /// A row counts when it holds records, or, unless `records_only`, when it has counted keys.
    fn left_in(&self, stated: &Stated, folder: &Folder, records_only: bool) -> Vec<&RegisteredBase> {
        let asked = Folder::folded(folder);
        // A view of notes wider or narrower than a gone base's folder keeps no records, and refusing it would refuse
        // everything it shows.
        let keeps_records = !matches!(stated.storage, Storage::Notes | Storage::Unreadable { records: false });
        self.rows()
            .iter()
            .filter(|row| {
                row.role == BaseRole::Primary
                    && {
                        let held = Folder::folded(&Folder::from(&row.location));
                        held.path == asked.path || (keeps_records && held.shared_with(&asked).is_some())
                    }
                    && !exists_exactly(self.vault.root.path(), &row.location.path)
                    && self.holders(&row.id).next().is_none()
                    && !self.stranded.contains(&row.id)
            })
            .filter(|row| {
                let held = (self.holdings)(&row.id);
                held.holds_records || (!records_only && held.counted_keys)
            })
            .collect()
    }

    fn declared(&self, base: &str, stated: &Stated, lost: bool) -> Declared {
        let id = stated.id.valid();
        let by_id = id.and_then(|id| self.row_with_id(id));
        let copy = by_id.is_some_and(|row| self.is_copy(base, row));
        // A sidecar with no id takes up what is registered at its path, unless a base renamed from there holds it.
        let by_path = match id {
            None => self.row_at(base).filter(|row| self.holders(&row.id).next().is_none()),
            Some(_) => None,
        };
        let own = by_id.filter(|_| !copy).or(by_path);
        let mut declared = Declared {
            declaration: Declaration::Notes,
            folder: stated.folder.clone(),
            template: stated.template.clone(),
            row: own.cloned(),
            copy,
        };
        let primary_row = own.is_some_and(|row| row.role == BaseRole::Primary);
        // A primary row recorded at this path that the sidecar's id does not lead to, and no other base holds.
        let primary_here = self
            .row_at(base)
            .filter(|row| row.role == BaseRole::Primary && self.holders(&row.id).next().is_none());
        let holds_records = |row: &RegisteredBase| (self.holdings)(&row.id).holds_records;
        // The id leads to one row and the path to another that holds records: which is this base's cannot be told.
        let two_answers = by_id.is_some_and(|row| row.location.path != base) && primary_here.is_some_and(holds_records);
        let refused = |issue: RecordIssue| Declaration::Unusable(Arc::new(issue));
        let owned = || base.to_owned();
        // A row at this path that a renamed base holds is not this base's, so it answers nothing for it, and nor does
        // one of its own that holds no record.
        let left = stated
            .folder
            .as_ref()
            .filter(|_| id.is_none() && !by_path.is_some_and(holds_records))
            .map(|folder| self.left_in(stated, folder, by_path.is_some()))
            .unwrap_or_default();
        declared.declaration = match &stated.storage {
            Storage::Refused(issue) => Declaration::Unusable(Arc::clone(issue)),
            _ if two_answers
                || (copy && (stated.is_primary() || by_id.is_some_and(|row| row.role == BaseRole::Primary))) =>
            {
                refused(RecordIssue::BaseCopied {
                    base: owned(),
                    original: by_id.map(|row| row.location.path.clone()).unwrap_or_default(),
                    own: self.unheld_at(base),
                })
            }
            _ if !left.is_empty() => refused(RecordIssue::BaseUnnamed {
                base: owned(),
                ids: left.iter().map(|row| row.id.as_ref().to_owned()).collect(),
                gone: left.iter().map(|row| row.location.path.clone()).collect(),
                own: by_path.map(|row| row.id.as_ref().to_owned()),
            }),
            Storage::Unreadable { records } => {
                if *records || primary_row {
                    refused(RecordIssue::UnreadableDeclaration { base: owned() })
                } else {
                    Declaration::Notes
                }
            }
            // Records are never put back into notes by editing a sidecar. A row holding none, found only by its path,
            // is what is left once a person has deleted the records and taken the keys away.
            Storage::Notes => {
                if (primary_row && by_id.is_some()) || primary_here.is_some_and(holds_records) {
                    refused(RecordIssue::PrimaryChanged { base: owned() })
                } else {
                    Declaration::Notes
                }
            }
            Storage::Copy(definition) => {
                if primary_row || primary_here.is_some() {
                    refused(RecordIssue::PrimaryChanged { base: owned() })
                } else {
                    Declaration::Copied(self.copy_of(base, definition, &declared, lost))
                }
            }
            Storage::Primary(Err(issue)) => Declaration::Unusable(Arc::clone(issue)),
            Storage::Primary(Ok(definition)) => self.primary(definition, &mut declared, lost),
        };
        // A base refused while its own files name no folder claims the one its records were registered in.
        if declared.folder.is_none() && matches!(declared.declaration, Declaration::Unusable(_)) {
            declared.folder = own.map(|row| Folder::from(&row.location));
        }
        declared
    }

    fn copy_of(
        &self,
        base: &str,
        definition: &Result<Arc<BaseDefinition>, Arc<RecordIssue>>,
        declared: &Declared,
        lost: bool,
    ) -> Result<Arc<SqliteBase>, Arc<RecordIssue>> {
        if declared.copy {
            return Err(Arc::new(RecordIssue::BaseCopied {
                base: base.to_owned(),
                original: String::new(),
                own: self.unheld_at(base),
            }));
        }
        match self.register {
            Register::Unusable(why) => return Err(Arc::new(why.refusing(base))),
            // Building the copy now would put a new database where a lost one belongs.
            Register::Absent if lost => {
                return Err(Arc::new(Unusable::Database(RecordsError::Missing).refusing(base)));
            }
            Register::Absent | Register::Rows(_) => {}
        }
        definition.clone().map(|definition| {
            Arc::new(SqliteBase {
                definition,
                row: declared.row.clone(),
            })
        })
    }

    fn primary(&self, definition: &Arc<BaseDefinition>, declared: &mut Declared, lost: bool) -> Declaration {
        let base = definition.base.as_str();
        let refused = |issue: RecordIssue| Declaration::Unusable(Arc::new(issue));
        match self.register {
            Register::Unusable(why) => return refused(why.refusing(base)),
            Register::Absent if lost => return refused(Unusable::Database(RecordsError::Missing).refusing(base)),
            Register::Absent | Register::Rows(_) => {}
        }
        if definition.id.is_some() && declared.row.is_none() {
            return refused(RecordIssue::BaseMissing {
                base: base.to_owned(),
                registered: self.unheld_at(base),
            });
        }
        // The folder that holds the records stays claimed, so that nothing there passes for a note.
        if let Some(row) = &declared.row
            && row.role == BaseRole::Primary
            && Folder::from(&row.location) != definition.folder
        {
            let folder = Folder::from(&row.location);
            // Another folder is accepted only when it is seen to hold every record, never on a failure to look.
            let issue = match (self.record_paths)(&row.id) {
                Ok(paths) if paths.iter().all(|path| definition.folder.holds(path)) => None,
                Ok(_) => Some(RecordIssue::FolderChanged {
                    base: base.to_owned(),
                    folder: folder.path.clone(),
                }),
                Err(issue) => Some(issue.about(base)),
            };
            if let Some(issue) = issue {
                declared.folder = Some(folder);
                return refused(issue);
            }
        }
        Declaration::Sqlite(Arc::new(SqliteBase {
            definition: Arc::clone(definition),
            row: declared.row.clone(),
        }))
    }
}
