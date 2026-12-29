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
    #[error("{base} has had a record database, but its sidecar no longer declares sqlite as its primary store")]
    PrimaryChanged { base: String },
    #[error("a record of {base} cannot be placed at {path}, which is not among its records' paths")]
    OutsideScope { base: String, path: String },
    #[error("the records below {folder} belong to more than one base")]
    FolderSpansBases { folder: String },
    #[error("the text for {path} cannot be kept as a record without changing it")]
    Unrepresentable { path: String },
    #[error("{base} could not be marked in its sidecar as having a record database")]
    Stamp { base: String },
    #[error("the sidecar of {base} holds a database_id that is not one")]
    InvalidDatabaseId { base: String },
    #[error("{base} is a copy: another base holds the record database its sidecar names")]
    DatabaseShared { base: String },
    #[error("more than one record database names {base} as its owner, and its sidecar names none")]
    DatabaseAmbiguous { base: String },
    #[error("{sidecar} names a record database but has no .base file of its name beside it")]
    SidecarStranded { sidecar: String },
    #[error("a record database holds the records of {base}, but its sidecar is gone or no longer declares sqlite")]
    DatabaseUnnamed { base: String, database: String },
    /// A base over the folder of one that has gone, whose records a database is marked as holding.
    #[error(
        "{base} has the records folder of {gone}, which is no longer in the vault: the marker records/{database}.primary in the state directory says records/{database}.sqlite holds the records of {gone}"
    )]
    Orphaned {
        base: String,
        gone: String,
        database: String,
        code: &'static str,
        /// Whether the database can be read.
        readable: bool,
    },
    #[error("the filters of {base} no longer name a folder that holds all its records, which are in {folder}")]
    FolderChanged { base: String, folder: String },
    #[error("{path} cannot be moved there without parting a base of records from its sidecar or its records")]
    BaseMoveUnsupported { path: String },
    #[error("{base} has a record database that its sidecar does not name yet, so it cannot be moved")]
    BaseUnstamped { base: String },
    #[error("{path} is the sidecar of a base of records and is not moved on its own")]
    SidecarMoveUnsupported { path: String },
    #[error("{path} is the sidecar of a base of records and is not deleted on its own")]
    SidecarDeleteUnsupported { path: String },
    #[error("{base} cannot be deleted while its database holds records")]
    BaseHoldsRecords { base: String },
    #[error(
        "the record database of {base} cannot be used ({code}), and records/{database}.primary in the state directory says it holds the base's records"
    )]
    Marked {
        base: String,
        database: String,
        code: &'static str,
    },
    /// A write that would leave no trace of which database holds a base's records, while that database cannot be used.
    #[error(
        "nothing was written: the record database of {base} cannot be used ({code}), and this would stop its sidecar naming it as the base's primary store"
    )]
    Unguarded {
        base: String,
        code: &'static str,
        /// Whether a marker names the database too.
        marker: bool,
        /// The database the sidecar names.
        database: String,
        /// The database that is the base's own, which is that one unless another is found to be.
        own: String,
    },
    /// A write that would part a base from the database that holds its records and can be read.
    #[error(
        "nothing was written: the record database of {base} holds its records, and this would part its sidecar from it ({code})"
    )]
    Parted {
        base: String,
        code: &'static str,
        /// The database that is the base's own.
        own: String,
    },
    /// A tool may not move a base whose database cannot follow it.
    #[error("{base} was not moved: its record database cannot be used ({code}), so it could not follow the base")]
    Unfollowable { base: String, code: &'static str },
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
            Self::InvalidDatabaseId { .. } => "records/invalid-database-id",
            Self::DatabaseShared { .. } => "records/database-shared",
            Self::DatabaseAmbiguous { .. } => "records/database-ambiguous",
            Self::SidecarStranded { .. } => "records/sidecar-stranded",
            Self::DatabaseUnnamed { .. } => "records/database-unnamed",
            Self::FolderChanged { .. } => "records/folder-changed",
            Self::BaseMoveUnsupported { .. } => "records/base-move-unsupported",
            Self::BaseUnstamped { .. } => "records/base-unstamped",
            Self::SidecarMoveUnsupported { .. } => "records/sidecar-move-unsupported",
            Self::SidecarDeleteUnsupported { .. } => "records/sidecar-delete-unsupported",
            Self::BaseHoldsRecords { .. } => "records/base-holds-records",
            Self::Held(issue) => issue.code(),
            Self::Marked { code, .. }
            | Self::Unguarded { code, .. }
            | Self::Parted { code, .. }
            | Self::Orphaned { code, .. }
            | Self::Unfollowable { code, .. } => code,
            Self::Frontmatter(source) => source.code(),
            Self::Database(source) => source.code(),
        }
    }

    /// Whether the issue is that the database a marker names cannot be used, which a rebuild may lift.
    pub(crate) const fn lacks_database(&self) -> bool {
        matches!(self, Self::Marked { .. } | Self::Orphaned { readable: false, .. })
    }

    /// What to do about it. It names files and ids where the operator needs them.
    pub(crate) fn remediation(&self) -> Cow<'static, str> {
        let text: &'static str = match self {
            Self::DatabaseUnnamed { base, database } => return unnamed_remedy(base, database).into(),
            Self::Orphaned {
                base,
                gone,
                database,
                readable,
                ..
            } => return orphaned_remedy(base, gone, database, *readable).into(),
            Self::Unguarded {
                base,
                marker,
                database,
                own,
                ..
            } => return unguarded_remedy(base, database, own, *marker).into(),
            Self::Parted { base, own, .. } => return parted_remedy(base, own).into(),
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
                "Put primary: sqlite back in the sidecar. Deleting a record deletes its note, so to keep notes instead, first put it back and copy the text of every record out of the folder; then delete the records and remove primary, secondary, and database_id."
            }
            Self::OutsideScope { .. } => {
                "Omit folder and filename, or name a .md path among this base's own records, and retry."
            }
            Self::FolderSpansBases { .. } => "Move or delete the records of one base at a time.",
            Self::Unrepresentable { .. } => "Simplify the frontmatter's values, and retry.",
            Self::Stamp { .. } => "Check that the base's sidecar can be written, and retry.",
            Self::InvalidDatabaseId { .. } => {
                "Put back the database_id the server wrote, which is the file name of the base's database in the records folder of the state directory, and retry."
            }
            Self::DatabaseShared { .. } => {
                "Delete the copy's .base and then its sidecar. To start a new base from a copy, remove database_id from its sidecar and give its filters their own folder."
            }
            Self::DatabaseAmbiguous { .. } => {
                "Put the database_id of the database to use in the base's sidecar, and retry."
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
            Self::BaseUnstamped { .. } => {
                "Write any record of the base, which names its database in the sidecar, and retry."
            }
            Self::SidecarMoveUnsupported { .. } => "Move the .base file instead; its sidecar goes with it.",
            Self::SidecarDeleteUnsupported { .. } => "Delete the records, then the .base file, and the sidecar last.",
            Self::BaseHoldsRecords { .. } => {
                "Delete the base's records first. To move the base or rename it, move its .base file."
            }
            Self::Held(issue) => return issue.remediation(),
            Self::Marked { code, .. } => match *code {
                "records/database-busy" => {
                    "Retry once the other process has finished. To give the records up instead, remove database_id and database_role from the sidecar in a text editor and delete the marker records/<database id>.primary from the state directory."
                }
                _ => {
                    "Restore the database, or its state directory if the vault was moved, or once you approve the loss call doctor_resolve with the path of the .base file, its sidecar declaring primary: sqlite. To give the records up instead, remove database_id and database_role from the sidecar in a text editor and delete the marker records/<database id>.primary from the state directory."
                }
            },
            Self::Unfollowable { .. } => {
                "Put the database right first: run the doctor tool, which says what is wrong with it, then move the base."
            }
            Self::Frontmatter(source) => source.remediation(),
            Self::Database(source) => source.remediation(),
        };
        text.into()
    }
}

fn unnamed_remedy(base: &str, database: &str) -> String {
    format!(
        "In {}, {}; the database is then used again. If the sidecar is gone, write it again with those keys and the base's key settings.",
        sidecar_of(base),
        Naming(database)
    )
}

fn orphaned_remedy(base: &str, gone: &str, database: &str, readable: bool) -> String {
    let restore = if readable {
        String::new()
    } else {
        format!(
            "Restore records/{database}.sqlite, or the state directory if the vault was moved, or wait for another process to finish with it. "
        )
    };
    format!(
        "{restore}Put {gone} and its .md sidecar back. If {base} is that base renamed, then in {}, {}. If the records are not wanted, stop the server and remove records/{database}.sqlite, with any journal beside it, and records/{database}.primary from the state directory.",
        sidecar_of(base),
        Naming(database)
    )
}

fn unguarded_remedy(base: &str, database: &str, own: &str, marker: bool) -> String {
    let sidecar = sidecar_of(base);
    let first = if own == database {
        format!(
            "Restore records/{database}.sqlite, or the state directory if the vault was moved, or wait for another process to finish with it, leaving database_id: {database} in {sidecar}."
        )
    } else {
        format!("The database of {base} is {own}: in {sidecar}, {}.", Naming(own))
    };
    let and_delete = if marker {
        format!(", and delete the marker records/{database}.primary from the state directory")
    } else {
        String::new()
    };
    format!(
        "{first} To give the records up, remove database_id from the sidecar in a text editor, not through the tools{and_delete}."
    )
}

fn parted_remedy(base: &str, own: &str) -> String {
    format!(
        "In {}, keep or set database_id: {own} and add no database_role. To give the records up, edit the sidecar in a text editor, not through the tools, and delete the marker records/{own}.primary from the state directory.",
        sidecar_of(base)
    )
}

/// What a sidecar is to say for its base to use the database with this id.
struct Naming<'a>(&'a str);

impl std::fmt::Display for Naming<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "set database_id: {} and primary: sqlite (with secondary: none or notes), keep or restore the template link, and remove database_role",
            self.0
        )
    }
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
