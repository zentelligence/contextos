//! Why a record, or a whole base that keeps records, cannot be served.

use std::borrow::Cow;
use std::sync::Arc;

use contextos_core::RecordStoreError;
use contextos_obsidian::{BaseError, BaseSidecarError, FrontmatterError};
use contextos_records::{RecordColumnsError, RecordsError};
use thiserror::Error;

use super::declaration::sidecar_of;
use crate::tools::base_record_template::TemplateProblem;

/// How many notes a refusal names before it only counts them.
pub(super) const NAMED_UNFIT: usize = 10;

/// The notes that cannot be held as records, each by its path and why. Empty when the notes have not been looked at.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Unfit(pub(super) Vec<(String, String)>);

impl std::fmt::Display for Unfit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0.is_empty() {
            return formatter.write_str("they are copied into the database at the next write to the base");
        }
        write!(formatter, "{} of its notes cannot be held as records: ", self.0.len())?;
        for (index, (path, reason)) in self.0.iter().take(NAMED_UNFIT).enumerate() {
            let separator = if index == 0 { "" } else { "; " };
            write!(formatter, "{separator}{path} ({reason})")?;
        }
        match self.0.len().saturating_sub(NAMED_UNFIT) {
            0 => Ok(()),
            more => write!(formatter, "; and {more} more"),
        }
    }
}

/// Failures of the record store. No message carries a record's value.
#[derive(Debug, Error)]
pub(crate) enum RecordIssue {
    #[error("the sidecar or definition of {base} cannot be read, so where its records are kept is not known")]
    UnreadableDeclaration { base: String },
    #[error("the sidecar of {base} cannot be used: {source}")]
    Sidecar {
        base: String,
        #[source]
        source: BaseSidecarError,
    },
    #[error("the definition of {base} cannot be used: {source}")]
    Definition {
        base: String,
        #[source]
        source: BaseError,
    },
    #[error("{base} keeps records in sqlite, but its filters name no folder for them")]
    NoFolder { base: String },
    #[error("{base} declares a secondary record store that is not supported yet")]
    SecondaryUnsupported { base: String },
    #[error("{base} is the events base, whose records cannot be kept in sqlite")]
    EventsUnsupported { base: String },
    #[error("the template of {base} cannot be used: {problem}. {}", .problem.remediation())]
    Template { base: String, problem: TemplateProblem },
    #[error("the template of {base} cannot describe its records: {source}")]
    TemplateColumns {
        base: String,
        #[source]
        source: RecordColumnsError,
    },
    #[error("{base} and {other} both keep records in sqlite in the same folder")]
    FolderShared { base: String, other: String },
    #[error("{base} declares primary: sqlite, but its records are still its notes: {unfit}")]
    ImportIncomplete { base: String, unfit: Unfit },
    #[error(
        "the records of {base} are kept in the vault's database, but its sidecar no longer declares sqlite as its primary store"
    )]
    PrimaryChanged { base: String },
    #[error("a record of {base} cannot be placed at {path}, which is not among its records' paths")]
    OutsideScope { base: String, path: String },
    #[error("the records below {folder} belong to more than one base")]
    FolderSpansBases { folder: String },
    #[error("the text for {path} cannot be kept as a record without changing it")]
    Unrepresentable { path: String },
    #[error("{base} could not be marked in its sidecar as having a record database")]
    Stamp { base: String },
    #[error("the sidecar of {base} holds a base_id that is not one")]
    InvalidBaseId { base: String },
    #[error("{base} is a copy: the base_id its sidecar holds is that of {}", other_than(.original))]
    BaseCopied {
        base: String,
        original: String,
        /// The id registered at this base's own path, when that is another than the one it holds.
        own: Option<String>,
    },
    /// The database is there and has no row for the id the sidecar holds.
    #[error("the vault's record database has no base with the id the sidecar of {base} holds")]
    BaseMissing {
        base: String,
        /// The id registered at this base's path, when one is.
        registered: Option<String>,
    },
    #[error("{sidecar} holds a base_id but has no .base file of its name beside it")]
    SidecarStranded { sidecar: String },
    #[error(
        "{base} holds no base_id, and the vault's database holds records or keys for {}, which is no longer in the vault and had a records folder that overlaps this one's",
        .gone.join(" and ")
    )]
    BaseUnnamed {
        base: String,
        ids: Vec<String>,
        gone: Vec<String>,
        /// The id registered at this base's own path, when one is, which holds no record.
        own: Option<String>,
    },
    #[error("the filters of {base} no longer name a folder that holds all its records, which are in {folder}")]
    FolderChanged { base: String, folder: String },
    #[error("{path} cannot be moved there without parting a base of records from its sidecar or its records")]
    BaseMoveUnsupported { path: String },
    #[error("{path} is the sidecar of a base of records and is not moved on its own")]
    SidecarMoveUnsupported { path: String },
    #[error("{path} is the sidecar of a base of records and is not deleted on its own")]
    SidecarDeleteUnsupported { path: String },
    #[error("{base} cannot be deleted while its database holds records")]
    BaseHoldsRecords { base: String },
    /// A write that would part a base from the records the database holds for it.
    #[error(
        "nothing was written: this would change or remove the base_id of {base}, whose records are kept in the vault's database"
    )]
    BaseIdChanged { base: String, own: String },
    /// The vault's database, or the base's part of it, cannot be used.
    #[error("the records of {base} cannot be reached: {why}")]
    Unavailable {
        base: String,
        code: &'static str,
        remediation: &'static str,
        why: String,
    },
    #[error(
        "{base} cannot be served: the default folder for the vault's database lies inside a state directory, which may be deleted at any time"
    )]
    DirectoryInState { base: String },
    /// A tool may not move a base whose database cannot follow it.
    #[error("{base} was not moved: its record database cannot be used ({code}), so it could not follow the base")]
    Unfollowable { base: String, code: &'static str },
    /// A new database is not started while the vault cannot be searched for what would show one was lost.
    #[error(
        "{base} cannot be given a database: there is none, and whether one was lost cannot be told while {unsearched} cannot be read"
    )]
    Unsearched { base: String, unsearched: String },
    /// The standing refusal of a base that cannot be served, shared by every question about its folder.
    #[error(transparent)]
    Held(Arc<RecordIssue>),
    #[error(transparent)]
    Frontmatter(#[from] FrontmatterError),
    #[error(transparent)]
    Columns(#[from] RecordColumnsError),
    #[error(transparent)]
    Database(#[from] RecordsError),
}

impl RecordIssue {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::UnreadableDeclaration { .. } => "records/invalid-declaration",
            Self::Sidecar { source, .. } => source.code(),
            Self::Definition { source, .. } => source.code(),
            Self::NoFolder { .. } => "records/no-folder",
            Self::SecondaryUnsupported { .. } => "records/secondary-unsupported",
            Self::EventsUnsupported { .. } => "records/events-unsupported",
            Self::Template { .. } => "format/series-template",
            Self::TemplateColumns { source, .. } | Self::Columns(source) => source.code(),
            Self::FolderShared { .. } => "records/folder-shared",
            Self::ImportIncomplete { .. } => "records/import-incomplete",
            Self::PrimaryChanged { .. } => "records/primary-changed",
            Self::OutsideScope { .. } => "records/outside-scope",
            Self::FolderSpansBases { .. } => "records/folder-spans-bases",
            Self::Unrepresentable { .. } => "records/unrepresentable",
            Self::Stamp { .. } => "records/stamp-failed",
            Self::InvalidBaseId { .. } => "records/invalid-base-id",
            Self::BaseCopied { .. } => "records/base-copied",
            Self::BaseMissing { .. } => "records/base-missing",
            Self::SidecarStranded { .. } => "records/sidecar-stranded",
            Self::BaseUnnamed { .. } => "records/base-unnamed",
            Self::BaseIdChanged { .. } => "records/base-id-changed",
            Self::DirectoryInState { .. } => "records/sqlite-directory-in-state",
            Self::FolderChanged { .. } => "records/folder-changed",
            Self::BaseMoveUnsupported { .. } => "records/base-move-unsupported",
            Self::SidecarMoveUnsupported { .. } => "records/sidecar-move-unsupported",
            Self::SidecarDeleteUnsupported { .. } => "records/sidecar-delete-unsupported",
            Self::BaseHoldsRecords { .. } => "records/base-holds-records",
            Self::Unsearched { .. } => "records/database-missing",
            Self::Held(issue) => issue.code(),
            Self::Unavailable { code, .. } | Self::Unfollowable { code, .. } => code,
            Self::Frontmatter(source) => source.code(),
            Self::Database(source) => source.code(),
        }
    }

    /// The same failure, naming `base` when it is one of the database as a whole, or of the base's place in it.
    pub(crate) fn about(self, base: &str) -> Self {
        match self {
            Self::Database(
                source @ (RecordsError::Missing
                | RecordsError::Incompatible
                | RecordsError::Damaged
                | RecordsError::Busy
                | RecordsError::Interrupted
                | RecordsError::BaseMissing { .. }
                | RecordsError::Storage { .. }
                | RecordsError::Folder { .. }
                | RecordsError::Place { .. }),
            ) => super::ownership::Unusable::Database(source).refusing(base),
            other => other,
        }
    }

    /// What to do about it. It names files and ids where the operator needs them.
    pub(crate) fn remediation(&self) -> Cow<'static, str> {
        let text: &'static str = match self {
            Self::BaseUnnamed { base, ids, own, .. } => return unnamed_remedy(base, ids, own.as_deref()).into(),
            Self::BaseIdChanged { base, own } => return changed_remedy(base, own).into(),
            Self::UnreadableDeclaration { .. } => {
                "Correct the base's .base file and its .md sidecar so both can be read, and retry."
            }
            Self::Sidecar { source, .. } => source.remediation(),
            Self::Definition { source, .. } => source.remediation(),
            Self::NoFolder { .. } => {
                "Give the .base's own filters a folder with file.inFolder(\"...\") or file.folder == \"...\", or remove primary: sqlite from its sidecar, and retry."
            }
            Self::SecondaryUnsupported { .. } => {
                "Set secondary to none, to sqlite beside primary: notes, or to notes beside primary: sqlite, and retry."
            }
            Self::EventsUnsupported { .. } => "Remove primary and secondary from the events base's sidecar, and retry.",
            Self::Template { .. } => "Correct the template the sidecar's template link names, and retry.",
            Self::TemplateColumns { source, .. } | Self::Columns(source) => source.remediation(),
            Self::FolderShared { .. } => "Give each sqlite base its own records folder, and retry.",
            Self::ImportIncomplete { .. } => {
                "Correct each note named, outside the server or with primary: notes restored so that the tools can write to them, then declare primary: sqlite and retry."
            }
            Self::PrimaryChanged { .. } => {
                "Put primary: sqlite back in the sidecar, with its base_id as it was. Deleting a record deletes its note, so to keep notes instead, first put it back and copy the text of every record out of the folder; then delete the records and, in a text editor, remove primary, secondary, and base_id."
            }
            Self::OutsideScope { .. } => {
                "Omit folder and filename, or name a .md path among this base's own records, and retry."
            }
            Self::FolderSpansBases { .. } => "Move or delete the records of one base at a time.",
            Self::Unrepresentable { .. } => "Simplify the frontmatter's values, and retry.",
            Self::Stamp { .. } => "Check that the base's sidecar can be written, and retry.",
            Self::InvalidBaseId { .. } => {
                "Put back the base_id the server wrote, 32 lower-case hexadecimal characters, or remove the line so that the base takes up the records registered at its path, and retry."
            }
            Self::BaseCopied { base, own, .. } => {
                return restoring(
                    "Delete the copy's .base and then its sidecar. To start a new base from a copy, remove base_id from its sidecar and give its filters their own folder.",
                    base,
                    own.as_deref(),
                );
            }
            Self::BaseMissing { base, registered } => {
                // Records registered at this path are taken up by a base with no id, so removing it gives none up.
                let remedy = if registered.is_some() {
                    "Restore a bases.sqlite that holds the base. Once you approve what it loses, doctor_resolve with the path of the .base file rebuilds the base from its notes."
                } else {
                    "Restore a bases.sqlite that holds the base. Once you approve what it loses, doctor_resolve with the path of the .base file rebuilds the base from its notes. To give the records up, remove base_id from the sidecar in a text editor."
                };
                return restoring(remedy, base, registered.as_deref());
            }
            Self::SidecarStranded { .. } => {
                "Give the sidecar its base's name: move it beside that .base file as <name>.md, or rename the .base file back."
            }
            Self::FolderChanged { .. } => {
                "Put back the folder, and whether folders below it are included, in the filters of the .base file. To use another folder, move the records there while the filters name one that holds both."
            }
            Self::BaseMoveUnsupported { .. } => {
                "Move the .base file, within its vault and outside dot folders, keeping its .base extension; its sidecar goes with it. Move a folder of records separately."
            }
            Self::SidecarMoveUnsupported { .. } => "Move the .base file instead; its sidecar goes with it.",
            Self::SidecarDeleteUnsupported { .. } => "Delete the records, then the .base file, and the sidecar last.",
            Self::BaseHoldsRecords { .. } => {
                "Delete the base's records first. To move the base or rename it, move its .base file."
            }
            Self::Unsearched { .. } => {
                "Let the server list and read the folder or file named, or move it out of the vault, and retry."
            }
            Self::Held(issue) => return issue.remediation(),
            Self::Unavailable { code, remediation, .. } => return unavailable_remedy(code, remediation),
            Self::DirectoryInState { .. } => {
                "Set [[vault]] sqlite_directory to a folder that lies in no state directory, and restart the server."
            }
            Self::Unfollowable { .. } => {
                "Put the database right first: run the doctor tool, which says what is wrong with it, then move the base."
            }
            Self::Frontmatter(source) => source.remediation(),
            Self::Database(source) => source.remediation(),
        };
        text.into()
    }
}

fn unnamed_remedy(base: &str, ids: &[String], own: Option<&str>) -> String {
    let own = own.map_or_else(String::new, |own| {
        format!(" To keep the base registered at this path, which holds no record, set base_id: {own} instead.")
    });
    format!(
        "In {}, set base_id: {} and primary: sqlite (with secondary: none or notes), keep or restore the template link, and have the filters name the records folder that went; the base then takes up those records and keys. If the sidecar is gone, write it again with those keys and the base's key settings. A new base that is not the one that went needs a records folder that overlaps none of the gone base's.{own}",
        sidecar_of(base),
        ids.join(" or ")
    )
}

fn changed_remedy(base: &str, own: &str) -> String {
    format!(
        "In {}, keep base_id: {own}. Removing it does not give the records up, since a base with no id takes up again what is registered at its path. To give them up, delete the records with the tools first.",
        sidecar_of(base)
    )
}

/// What to do about a database that cannot be used, which for a lost one includes rebuilding it.
fn unavailable_remedy(code: &str, remediation: &'static str) -> Cow<'static, str> {
    // What removing base_id does depends on what else is lost with the database.
    let giving_up = match code {
        "records/database-missing" => {
            "To give the records up, remove base_id from the sidecar of every sqlite base in this vault in a text editor: while any of them holds one, the database counts as lost and each stays refused. Once another base has been rebuilt, removing this one's base_id gives up its records alone."
        }
        "records/database-damaged" => {
            "Removing base_id does not give the records up while the damaged file is there, since every sqlite base is refused until the database is restored or rebuilt. A base that a rebuild cannot carry across can be given up that way afterwards."
        }
        "records/base-missing" => "To give the records up, remove base_id from the sidecar in a text editor.",
        _ => return remediation.into(),
    };
    format!(
        "{remediation} Once you approve what it loses, doctor_resolve with the path of the .base file rebuilds the base from its notes. {giving_up}"
    )
    .into()
}

/// `remedy`, led by the id to put back when one is registered at the base's own path.
fn restoring(remedy: &'static str, base: &str, registered: Option<&str>) -> Cow<'static, str> {
    match registered {
        Some(id) => format!(
            "This path's own records are registered under another id: if they are this base's, set base_id: {id} in {}. Otherwise: {remedy}",
            sidecar_of(base)
        )
        .into(),
        None => remedy.into(),
    }
}

fn other_than(original: &str) -> &str {
    if original.is_empty() { "another base" } else { original }
}

/// The issue as the port reports it: the failures that mean what a file failure means keep that meaning, and every
/// other keeps its own stable code.
impl From<&RecordIssue> for RecordStoreError {
    fn from(issue: &RecordIssue) -> Self {
        match issue {
            RecordIssue::Database(RecordsError::NotFound { path, .. }) => Self::NotFound { path: path.clone() },
            RecordIssue::Database(RecordsError::DuplicatePath { path, .. }) => {
                Self::AlreadyExists { path: path.clone() }
            }
            RecordIssue::Database(RecordsError::Conflict { path, current, .. }) => Self::Conflict {
                path: path.clone(),
                current_hash: Some(current.clone()),
            },
            _ => Self::Refused {
                code: issue.code(),
                message: issue.to_string(),
                remediation: issue.remediation(),
            },
        }
    }
}

impl From<RecordIssue> for RecordStoreError {
    fn from(issue: RecordIssue) -> Self {
        Self::from(&issue)
    }
}
