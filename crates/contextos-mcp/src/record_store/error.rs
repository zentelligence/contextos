//! Why a record, or a whole base that keeps records, cannot be served.

use std::sync::Arc;

use contextos_core::RecordStoreError;
use contextos_obsidian::{BaseError, BaseSidecarError, FrontmatterError};
use contextos_records::{RecordColumnsError, RecordsError};
use thiserror::Error;

use crate::tools::base_record_template::TemplateProblem;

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
    #[error("{base} has earlier records as notes, which have not been imported into a database")]
    ImportRequired { base: String },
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
            Self::ImportRequired { .. } => "records/import-required",
            Self::PrimaryChanged { .. } => "records/primary-changed",
            Self::OutsideScope { .. } => "records/outside-scope",
            Self::FolderSpansBases { .. } => "records/folder-spans-bases",
            Self::Unrepresentable { .. } => "records/unrepresentable",
            Self::Stamp { .. } => "records/stamp-failed",
            Self::Held(issue) => issue.code(),
            Self::Frontmatter(source) => source.code(),
            Self::Database(source) => source.code(),
        }
    }

    pub(crate) fn remediation(&self) -> &'static str {
        match self {
            Self::UnreadableDeclaration { .. } => {
                "Correct the base's .base file and its .md sidecar so both can be read, and retry."
            }
            Self::Sidecar { source, .. } => source.remediation(),
            Self::Definition { source, .. } => source.remediation(),
            Self::NoFolder { .. } => {
                "Give the .base's own filters a folder with file.inFolder(\"...\") or file.folder == \"...\", or remove primary: sqlite from its sidecar, and retry."
            }
            Self::SecondaryUnsupported { .. } => {
                "Set secondary to none, or to notes beside primary: sqlite, and retry."
            }
            Self::EventsUnsupported { .. } => "Remove primary and secondary from the events base's sidecar, and retry.",
            Self::Template { .. } => "Correct the template the sidecar's template link names, and retry.",
            Self::TemplateColumns { source, .. } | Self::Columns(source) => source.remediation(),
            Self::FolderShared { .. } => "Give each sqlite base its own records folder, and retry.",
            Self::ImportRequired { .. } => {
                "Importing notes into a database is not supported yet: remove primary: sqlite from the sidecar to keep these records as notes, or declare the sqlite records under a new base with its own folder."
            }
            Self::PrimaryChanged { .. } => {
                "Put primary: sqlite back in the sidecar. To give up the database's records and keep notes, also remove database_created from the sidecar."
            }
            Self::OutsideScope { .. } => {
                "Omit folder and filename, or name a .md path among this base's own records, and retry."
            }
            Self::FolderSpansBases { .. } => "Move or delete the records of one base at a time.",
            Self::Unrepresentable { .. } => "Simplify the frontmatter's values, and retry.",
            Self::Stamp { .. } => "Check that the base's sidecar can be written, and retry.",
            Self::Held(issue) => issue.remediation(),
            Self::Frontmatter(source) => source.remediation(),
            Self::Database(source) => source.remediation(),
        }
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
