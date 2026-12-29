//! What one base declares about where its records are kept, read from its `.base` file, its sidecar, and, for a base
//! that keeps them in SQLite, the template that declares their columns.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use contextos_core::{VaultPath, VaultPathInput, VaultRoot, VaultSet};
use contextos_fs::{AttachmentRequest, Filesystem};
use contextos_obsidian::{
    BaseDocument, BaseSidecar, BaseSidecarError, FrontmatterDocument, RecordStore as DeclaredStore, RecordsFolder,
    records_folder,
};
use contextos_records::{
    Access, DatabaseId, DatabaseRole, DatabaseSummary, RecordColumns, RecordsError, database_ids, database_summary_as,
    record_paths_as,
};
use serde_json::{Map, Value};

use super::error::RecordIssue;
use super::identity::holds;
use crate::tools::base_record_template::{TemplateProblem, TemplateReader, TemplateSpec, TemplateVault};

/// The sidecar key holding the permanent id of a base's database, which the server stamps once it has created it.
pub(super) const DATABASE_ID: &str = "database_id";

/// The sidecar key the server sets to [`COPY_ROLE`] beside the id of a database that only copies the base's notes, and
/// removes before making that database primary. Without it a database that is gone is never built again.
pub(super) const DATABASE_ROLE: &str = "database_role";
pub(super) const COPY_ROLE: &str = "secondary";

/// One vault's files as declarations are read from them: the plain files, never the records.
#[derive(Clone, Copy)]
pub(super) struct DeclaringVault<'a> {
    pub(super) files: &'a Filesystem,
    pub(super) roots: &'a VaultSet,
    pub(super) root: &'a VaultRoot,
    pub(super) state_directory: &'a Path,
    pub(super) access: Access,
}

impl DeclaringVault<'_> {
    /// The validated path of `relative`, or `None` when it cannot be one.
    pub(super) fn path(&self, relative: &str) -> Option<VaultPath> {
        VaultPath::try_from(VaultPathInput {
            roots: self.roots,
            raw: &format!("{}://{relative}", self.root.name()),
        })
        .ok()
    }

    /// The file at `relative` as text, unreadable bytes replaced, so that a damaged declaration can still be asked
    /// what it meant; with whether it was text to begin with.
    pub(super) fn text(&self, relative: &str) -> Option<(String, bool)> {
        let path = self.path(relative)?;
        let bytes = self.files.read_attachment(&AttachmentRequest { path }).ok()?.bytes;
        let text = String::from_utf8_lossy(&bytes);
        let exact = matches!(text, std::borrow::Cow::Borrowed(_));
        Some((text.into_owned(), exact))
    }

    /// What the database `id` says of itself, or `None` when there is none.
    pub(super) fn summary(&self, id: &DatabaseId) -> Result<Option<DatabaseSummary>, RecordsError> {
        database_summary_as(self.access, self.state_directory, id)
    }

    /// The databases that record the base at `base` as their owner and hold the only full copy of records.
    fn primaries_owned_by(&self, base: &str) -> Vec<DatabaseId> {
        let mut owned = self.databases_owned_by(base);
        owned.retain(|id| matches!(self.summary(id), Ok(Some(summary)) if summary.role == DatabaseRole::Primary));
        owned
    }

    /// Whether the database `id` is a base's primary store. When it can be asked, it answers for itself. One that is
    /// gone or cannot be read is taken to be primary unless the sidecar is `marked` as holding a copy's id.
    pub(super) fn holds_primary(&self, id: &DatabaseId, marked: bool) -> bool {
        match self.summary(id) {
            Ok(Some(summary)) => summary.role == DatabaseRole::Primary,
            Ok(None) => !marked,
            Err(error) => {
                tracing::warn!(code = error.code(), "a record database could not be read");
                !marked
            }
        }
    }

    /// The records folder the filters of the `.base` file at `base` name.
    pub(super) fn declared_folder(&self, base: &str) -> Option<Folder> {
        let (text, _) = self.text(base)?;
        Folder::named_by(&BaseDocument::try_from(text.as_str()).ok()?)
    }

    /// The folder the primary database `id` last had its records in, when `folder` does not hold every one of them.
    fn folder_left(&self, base: &str, id: &DatabaseId, folder: &Folder) -> FolderCheck {
        // A database that cannot be read says so when it is used.
        let Ok(Some(summary)) = self.summary(id) else {
            return FolderCheck::NotMade;
        };
        // Another base's own database is not this one's to follow: the base naming it is a copy, whose own folder is
        // the one to refuse.
        if summary.owner.base != base && holds(*self, &summary.owner.base, id) {
            return FolderCheck::Holds;
        }
        let recorded = Folder {
            path: summary.owner.folder,
            includes_subfolders: summary.owner.includes_subfolders,
        };
        if summary.role != DatabaseRole::Primary || recorded == *folder {
            return FolderCheck::Holds;
        }
        match record_paths_as(self.access, self.state_directory, id) {
            Ok(paths) if paths.iter().any(|path| !folder.holds(path)) => FolderCheck::Left(recorded),
            Ok(_) => FolderCheck::Holds,
            Err(_) => FolderCheck::NotMade,
        }
    }

    /// The databases that record the base at `base` as their owner. One that cannot be read can be attributed to no
    /// base, so it is passed over.
    pub(super) fn databases_owned_by(&self, base: &str) -> Vec<DatabaseId> {
        let ids = database_ids(self.state_directory).unwrap_or_else(|error| {
            tracing::warn!(kind = %error.kind(), "the record databases could not be listed");
            BTreeSet::default()
        });
        ids.into_iter()
            .filter(|id| match self.summary(id) {
                Ok(summary) => summary.is_some_and(|summary| summary.owner.base == base),
                Err(error) => {
                    tracing::warn!(code = error.code(), "a record database could not be read");
                    false
                }
            })
            .collect()
    }

    /// What the file at `sidecar` says about a record database, or `None` when there is no such file.
    pub(super) fn sidecar_facts(&self, sidecar: &str) -> Option<SidecarFacts> {
        if !self.root.path().join(sidecar).is_file() {
            return None;
        }
        let Some((text, exact)) = self.text(sidecar) else {
            return Some(SidecarFacts::Unreadable { sqlite: false });
        };
        let parsed = FrontmatterDocument::try_from(text.as_str()).ok().filter(|_| exact);
        let Some(document) = parsed else {
            return Some(SidecarFacts::Unreadable {
                sqlite: mentions_records(&text),
            });
        };
        let frontmatter = document.frontmatter();
        let named_sqlite = frontmatter.get("primary").and_then(Value::as_str) == Some("sqlite");
        let id = frontmatter
            .get(DATABASE_ID)
            .map_or(HeldId::Absent, |value| match SidecarId::from(value).0 {
                Some(id) => HeldId::Valid(id),
                None => HeldId::Invalid,
            });
        // Where the sidecar does not say so, the database it names may still be a primary one.
        let sqlite = named_sqlite
            || match &id {
                HeldId::Absent => false,
                HeldId::Invalid => true,
                HeldId::Valid(id) => self.holds_primary(id, marked_copy(frontmatter)),
            };
        Some(SidecarFacts::Read { sqlite, id })
    }
}

/// Whether the database could be asked if the folder holds all its records. Unanswered, the declaration is to be read
/// again, so that a folder changed meanwhile is not taken for the records'.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Asked {
    Answered,
    Unanswered,
}

/// Whether the folder a base names holds all its database's records.
enum FolderCheck {
    Holds,
    /// Some are in the folder the database records.
    Left(Folder),
    /// The database could not be asked.
    NotMade,
}

/// What a sidecar says about a record database, read without judging the rest of its declaration.
pub(super) enum SidecarFacts {
    Read { sqlite: bool, id: HeldId },
    Unreadable { sqlite: bool },
}

impl SidecarFacts {
    /// Whether the sidecar is that of a base of records.
    pub(super) const fn is_sqlite(&self) -> bool {
        match self {
            Self::Read { sqlite, .. } | Self::Unreadable { sqlite } => *sqlite,
        }
    }

    /// The valid id the sidecar holds.
    pub(super) const fn id(&self) -> Option<&DatabaseId> {
        match self {
            Self::Read {
                id: HeldId::Valid(id), ..
            } => Some(id),
            _ => None,
        }
    }
}

/// What a sidecar holds as its `database_id`.
pub(super) enum HeldId {
    Absent,
    /// Something that is not an id.
    Invalid,
    Valid(DatabaseId),
}

/// A sidecar's `database_id`, checked before it can name a file.
struct SidecarId(Option<DatabaseId>);

impl From<&Value> for SidecarId {
    fn from(value: &Value) -> Self {
        Self(value.as_str().and_then(|text| DatabaseId::try_from(text).ok()))
    }
}

/// The folder a base's filters confine its records to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Folder {
    pub(super) path: String,
    pub(super) includes_subfolders: bool,
}

impl Folder {
    /// The folder the definition's own filters confine its records to.
    fn named_by(document: &BaseDocument) -> Option<Self> {
        records_folder(document.definition().get("filters")).map(|folder| Self {
            path: folder.path.to_owned(),
            includes_subfolders: folder.includes_subfolders,
        })
    }

    /// Whether a record of the base may be at `note`.
    pub(super) fn holds(&self, note: &str) -> bool {
        RecordsFolder {
            path: &self.path,
            includes_subfolders: self.includes_subfolders,
        }
        .contains(note)
    }

    /// Whether enumerating `folder` looks inside the records folder itself.
    pub(super) fn covers(&self, folder: &str) -> bool {
        folder == self.path
            || (self.includes_subfolders
                && folder
                    .strip_prefix(&self.path)
                    .is_some_and(|rest| rest.starts_with('/')))
    }
}

/// A base whose records are kept in SQLite and whose declaration can be used.
#[derive(Debug)]
pub(super) struct SqliteBase {
    /// The `.base` file's vault-relative path.
    pub(super) base: String,
    pub(super) columns: RecordColumns,
    /// The id of the base's database, once one has been created and the sidecar stamped with it.
    pub(super) id: Option<DatabaseId>,
    /// What that database said of itself when the declaration was read.
    pub(super) ownership: Ownership,
    /// The folder the base's filters confine its records to.
    pub(super) folder: Folder,
    /// Whether the sidecar counts any record written before there was a database.
    pub(super) assigned: bool,
    /// Whether every record is also written as a note at its path.
    pub(super) notes: bool,
    /// Whether the sidecar marks the database it names as a copy of the notes.
    pub(super) marked_copy: bool,
    /// The number the sidecar counts in each series.
    pub(super) numbers: Vec<(String, u64)>,
    pub(super) folder_check: Asked,
}

/// Whether the database a sidecar names was a primary recording its base as owner, in which case no marker has to be
/// asked about the base.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Ownership {
    Recorded,
    Unrecorded,
}

/// A base of notes that keeps a copy of them in SQLite, or why that copy cannot be kept.
pub(super) type CopyBase = Result<Arc<SqliteBase>, Arc<RecordIssue>>;

/// Where a base keeps its records.
#[derive(Clone, Debug)]
pub(super) enum Declaration {
    /// In notes, as every base that declares nothing else does.
    Notes,
    /// In notes, with a copy of each kept in SQLite. Everything is served as for a base of notes.
    Copied(CopyBase),
    Sqlite(Arc<SqliteBase>),
    /// The base declares something that cannot be served, so its folder, when known, is refused.
    Unusable(Arc<RecordIssue>),
}

/// One base as last read.
#[derive(Debug)]
pub(super) struct Declared {
    pub(super) declaration: Declaration,
    pub(super) folder: Option<Folder>,
    /// The template's vault-relative path, when one was resolved, so that a change to it is noticed.
    pub(super) template: Option<String>,
    /// The database the sidecar names, when it names one validly.
    pub(super) id: Option<DatabaseId>,
    /// Whether another base holds that database, so that this one is a copy of it.
    pub(super) copy: bool,
    /// Whether the sidecar calls the database it names a copy of the notes.
    pub(super) marked_copy: bool,
}

/// A base to read: its vault, its `.base` file, and the folder it named when last read.
pub(super) struct BaseToRead<'a> {
    pub(super) vault: DeclaringVault<'a>,
    pub(super) base: &'a str,
    pub(super) previous_folder: Option<Folder>,
}

/// The sidecar of the base at `base`.
pub(super) fn sidecar_of(base: &str) -> String {
    Path::new(base).with_extension("md").to_string_lossy().into_owned()
}

impl From<BaseToRead<'_>> for Declared {
    fn from(value: BaseToRead<'_>) -> Self {
        let BaseToRead {
            vault,
            base,
            previous_folder,
        } = value;
        let definition = vault.text(base).map(|(text, _)| BaseDocument::try_from(text.as_str()));
        let folder = match &definition {
            Some(Ok(document)) => Folder::named_by(document),
            // A definition that no longer reads keeps claiming the folder it last named.
            _ => previous_folder,
        };
        let mut declared = Self {
            declaration: Declaration::Notes,
            folder,
            template: None,
            id: None,
            copy: false,
            marked_copy: false,
        };
        let sidecar = sidecar_of(base);
        if !vault.root.path().join(&sidecar).exists() {
            return declared;
        }
        let unreadable =
            || Declaration::Unusable(Arc::new(RecordIssue::UnreadableDeclaration { base: base.to_owned() }));
        let Some((text, exact)) = vault.text(&sidecar) else {
            if !vault.primaries_owned_by(base).is_empty() {
                declared.declaration = unreadable();
            }
            return declared;
        };
        let parsed = FrontmatterDocument::try_from(text.as_str()).ok().filter(|_| exact);
        let Some(frontmatter) = parsed.map(|document| document.frontmatter().clone()) else {
            if mentions_records(&text) || !vault.primaries_owned_by(base).is_empty() {
                declared.declaration = unreadable();
            }
            return declared;
        };
        declared.id = frontmatter.get(DATABASE_ID).and_then(|value| SidecarId::from(value).0);
        declared.marked_copy = marked_copy(&frontmatter);
        let keys = StorageKeys::from(&frontmatter);
        // A database that is primary stays so, whatever the sidecar is edited to say.
        let reverted = matches!(keys, StorageKeys::Notes | StorageKeys::Copy)
            && frontmatter.contains_key(DATABASE_ID)
            && declared
                .id
                .as_ref()
                .is_none_or(|id| vault.holds_primary(id, marked_copy(&frontmatter)));
        let keys = match keys {
            StorageKeys::Notes | StorageKeys::Copy if reverted => StorageKeys::Refused(Refusal::PrimaryChanged),
            keys => keys,
        };
        let copied = match keys {
            StorageKeys::Notes => return declared,
            StorageKeys::Refused(refusal) => {
                declared.declaration = Declaration::Unusable(Arc::new(refusal.issue(base)));
                return declared;
            }
            StorageKeys::Copy => true,
            StorageKeys::Primary => false,
        };
        let sqlite = match definition {
            None => Err(RecordIssue::UnreadableDeclaration { base: base.to_owned() }),
            Some(Err(source)) => Err(RecordIssue::Definition {
                base: base.to_owned(),
                source,
            }),
            Some(Ok(_)) => {
                sqlite_base(vault, base, &frontmatter, declared.folder.as_ref()).map(|(sqlite, template)| {
                    declared.template = Some(template);
                    sqlite
                })
            }
        };
        declared.declaration = match sqlite {
            // The events base refuses SQLite in either position.
            Err(issue @ RecordIssue::EventsUnsupported { .. }) => Declaration::Unusable(Arc::new(issue)),
            sqlite if copied => Declaration::Copied(sqlite.map(Arc::new).map_err(Arc::new)),
            Ok(mut sqlite) => match sqlite.id.as_ref().map(|id| vault.folder_left(base, id, &sqlite.folder)) {
                // The folder that holds the records stays claimed, so that nothing there passes for a note.
                Some(FolderCheck::Left(left)) => {
                    let issue = RecordIssue::FolderChanged {
                        base: base.to_owned(),
                        folder: left.path.clone(),
                    };
                    declared.folder = Some(left);
                    Declaration::Unusable(Arc::new(issue))
                }
                check => {
                    if matches!(check, Some(FolderCheck::NotMade)) {
                        sqlite.folder_check = Asked::Unanswered;
                    }
                    Declaration::Sqlite(Arc::new(sqlite))
                }
            },
            Err(issue) => Declaration::Unusable(Arc::new(issue)),
        };
        declared
    }
}

/// Whether the sidecar marks the database it names as a copy of the notes.
pub(super) fn marked_copy(frontmatter: &Map<String, Value>) -> bool {
    frontmatter.get(DATABASE_ROLE).and_then(Value::as_str) == Some(COPY_ROLE)
}

/// Whether a sidecar that cannot be parsed still visibly says that a database holds the base's records.
fn mentions_records(text: &str) -> bool {
    let copy = text
        .lines()
        .any(|line| line.starts_with(DATABASE_ROLE) && line.contains(COPY_ROLE));
    text.lines().any(|line| {
        (line.starts_with(DATABASE_ID) && !copy) || (line.starts_with("primary:") && line.contains("sqlite"))
    })
}

/// What the sidecar's own storage keys settle before anything else is read.
enum StorageKeys {
    Notes,
    /// Notes hold the records, and SQLite is to keep a copy.
    Copy,
    Refused(Refusal),
    /// The sidecar names a primary store other than notes, which the sidecar codec then judges.
    Primary,
}

#[derive(Clone, Copy)]
enum Refusal {
    Secondary,
    PrimaryChanged,
}

impl Refusal {
    fn issue(self, base: &str) -> RecordIssue {
        let base = base.to_owned();
        match self {
            Self::Secondary => RecordIssue::SecondaryUnsupported { base },
            Self::PrimaryChanged => RecordIssue::PrimaryChanged { base },
        }
    }
}

impl From<&Map<String, Value>> for StorageKeys {
    fn from(frontmatter: &Map<String, Value>) -> Self {
        let named = |key| frontmatter.get(key).map(Value::as_str);
        let database_is_primary = !matches!(named("primary"), None | Some(Some("notes")));
        match named("secondary") {
            None | Some(Some("none")) => {}
            Some(Some("notes")) if database_is_primary => {}
            Some(Some("sqlite")) if !database_is_primary => return Self::Copy,
            _ => return Self::Refused(Refusal::Secondary),
        }
        if database_is_primary {
            Self::Primary
        } else {
            Self::Notes
        }
    }
}

fn sqlite_base(
    vault: DeclaringVault<'_>,
    base: &str,
    frontmatter: &Map<String, Value>,
    folder: Option<&Folder>,
) -> Result<(SqliteBase, String), RecordIssue> {
    let owned = || base.to_owned();
    let unusable_sidecar = |source| RecordIssue::Sidecar { base: owned(), source };
    let sidecar = BaseSidecar::try_from(frontmatter).map_err(unusable_sidecar)?;
    // The sidecar codec has accepted the store names, so one of them is SQLite; anything else is not served as SQLite.
    if !sidecar.storage().uses_sqlite() {
        return Err(RecordIssue::UnreadableDeclaration { base: owned() });
    }
    if base == crate::events_folder::EVENTS_BASE && frontmatter.contains_key("event_kinds") {
        return Err(RecordIssue::EventsUnsupported { base: owned() });
    }
    let folder = folder.cloned().ok_or_else(|| RecordIssue::NoFolder { base: owned() })?;
    let id = frontmatter
        .get(DATABASE_ID)
        .map(|value| {
            SidecarId::from(value)
                .0
                .ok_or_else(|| RecordIssue::InvalidDatabaseId { base: owned() })
        })
        .transpose()?;
    let declaration = sidecar.series_templates();
    let link = declaration
        .template_for(None)
        .ok_or_else(|| unusable_sidecar(BaseSidecarError::SqliteNeedsTemplate))?;
    let unusable = |problem| RecordIssue::Template { base: owned(), problem };
    let reader = TemplateReader::try_from(TemplateVault {
        filesystem: vault.files,
        roots: vault.roots,
        name: vault.root.name(),
    })
    .map_err(|_| unusable(TemplateProblem::NotFound))?;
    let sidecar_note = sidecar_of(base);
    let (template, fields) = reader
        .note(TemplateSpec {
            sidecar: &sidecar_note,
            link: link.as_ref(),
            fixed_fields: declaration.fixed_fields(),
        })
        .map_err(unusable)?;
    let columns =
        RecordColumns::try_from(&fields).map_err(|source| RecordIssue::TemplateColumns { base: owned(), source })?;
    let recorded = id.as_ref().is_some_and(|id| {
        matches!(vault.summary(id), Ok(Some(summary))
            if summary.role == DatabaseRole::Primary && summary.owner.base == base)
    });
    let ownership = if recorded {
        Ownership::Recorded
    } else {
        Ownership::Unrecorded
    };
    Ok((
        SqliteBase {
            ownership,
            base: owned(),
            columns,
            id,
            folder,
            assigned: sidecar.series().iter().any(|series| series.last_id() > 0),
            notes: sidecar.storage().secondary() == Some(DeclaredStore::Notes),
            marked_copy: marked_copy(frontmatter),
            numbers: sidecar
                .series()
                .iter()
                .map(|series| (series.prefix().to_owned(), series.last_id()))
                .collect(),
            folder_check: Asked::Answered,
        },
        template,
    ))
}
