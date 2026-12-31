//! What one base's own files say about where its records are kept: its `.base` file, its sidecar, and, for a base that
//! keeps them in SQLite, the template that declares their columns. Which rows of the vault's database are the base's is
//! judged separately, from what is read here.

use std::ops::Deref;
use std::path::Path;
use std::sync::Arc;

use contextos_core::{VaultPath, VaultPathInput, VaultRoot, VaultSet};
use contextos_fs::{AttachmentRequest, Filesystem};
use contextos_obsidian::{
    BaseDocument, BaseSidecar, BaseSidecarError, FrontmatterDocument, RecordStore as DeclaredStore, RecordsFolder,
    records_folder,
};
use contextos_records::{BaseId, BaseLocation, RecordColumns, RegisteredBase};
use serde_json::{Map, Value};

use super::discovery::{Presence, presence};
use super::error::RecordIssue;
use crate::tools::base_record_template::{TemplateProblem, TemplateReader, TemplateSpec, TemplateVault};

/// The sidecar key holding the permanent id of a base, which the server stamps once it has registered it.
pub(super) const BASE_ID: &str = "base_id";

/// One vault's files as declarations are read from them: the plain files, never the records.
#[derive(Clone, Copy)]
pub(super) struct DeclaringVault<'a> {
    pub(super) files: &'a Filesystem,
    pub(super) roots: &'a VaultSet,
    pub(super) root: &'a VaultRoot,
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

    /// What the file at `sidecar` says about where records are kept, or `None` when there is no such file.
    pub(super) fn sidecar_facts(&self, sidecar: &str) -> Option<SidecarFacts> {
        if presence(self.root.path(), sidecar) == Presence::Gone {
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
        Some(SidecarFacts::Read {
            sqlite: frontmatter.get("primary").and_then(Value::as_str) == Some("sqlite"),
            id: HeldId::from(frontmatter),
        })
    }
}

/// What a sidecar says about where records are kept, read without judging the rest of its declaration.
pub(super) enum SidecarFacts {
    Read { sqlite: bool, id: HeldId },
    Unreadable { sqlite: bool },
}

impl SidecarFacts {
    /// Whether the sidecar declares SQLite the primary store.
    pub(super) const fn is_sqlite(&self) -> bool {
        match self {
            Self::Read { sqlite, .. } | Self::Unreadable { sqlite } => *sqlite,
        }
    }

    /// The valid id the sidecar holds.
    pub(super) const fn id(&self) -> Option<&BaseId> {
        match self {
            Self::Read {
                id: HeldId::Valid(id), ..
            } => Some(id),
            _ => None,
        }
    }

    /// Whether the sidecar holds anything under `base_id`.
    pub(super) const fn names_a_base(&self) -> bool {
        matches!(
            self,
            Self::Read {
                id: HeldId::Invalid | HeldId::Valid(_),
                ..
            }
        )
    }
}

/// What a sidecar holds as its `base_id`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) enum HeldId {
    #[default]
    Absent,
    /// Something that is not an id.
    Invalid,
    Valid(BaseId),
}

impl HeldId {
    pub(super) const fn valid(&self) -> Option<&BaseId> {
        match self {
            Self::Valid(id) => Some(id),
            Self::Absent | Self::Invalid => None,
        }
    }
}

impl From<&Map<String, Value>> for HeldId {
    fn from(frontmatter: &Map<String, Value>) -> Self {
        match frontmatter.get(BASE_ID) {
            None | Some(Value::Null) => Self::Absent,
            Some(value) => value
                .as_str()
                .and_then(|text| BaseId::try_from(text).ok())
                .map_or(Self::Invalid, Self::Valid),
        }
    }
}

/// The folder a base's filters confine its records to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Folder {
    pub(super) path: String,
    pub(super) includes_subfolders: bool,
}

impl From<&BaseLocation> for Folder {
    fn from(location: &BaseLocation) -> Self {
        Self {
            path: location.folder.clone(),
            includes_subfolders: location.includes_subfolders,
        }
    }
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

/// What the files of a base that declares a SQLite store say, when they can be used.
#[derive(Debug)]
pub(super) struct BaseDefinition {
    /// The `.base` file's vault-relative path.
    pub(super) base: String,
    pub(super) columns: RecordColumns,
    /// The id the sidecar holds, once the server has stamped it.
    pub(super) id: Option<BaseId>,
    /// The folder the base's filters confine its records to.
    pub(super) folder: Folder,
    /// Whether the sidecar counts any record written before there was a database.
    pub(super) assigned: bool,
    /// Whether every record is also written as a note at its path.
    pub(super) notes: bool,
    /// The number the sidecar counts in each series.
    pub(super) numbers: Vec<(String, u64)>,
}

impl From<&BaseDefinition> for BaseLocation {
    fn from(definition: &BaseDefinition) -> Self {
        Self {
            path: definition.base.clone(),
            folder: definition.folder.path.clone(),
            includes_subfolders: definition.folder.includes_subfolders,
        }
    }
}

/// A base that declares a SQLite store, with the row of the vault's database that is its own.
#[derive(Clone, Debug)]
pub(super) struct SqliteBase {
    pub(super) definition: Arc<BaseDefinition>,
    /// `None` for a base that is new and not yet registered.
    pub(super) row: Option<RegisteredBase>,
}

impl Deref for SqliteBase {
    type Target = BaseDefinition;

    fn deref(&self) -> &BaseDefinition {
        &self.definition
    }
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

/// The store the sidecar's own storage keys name.
#[derive(Clone, Debug, Default)]
pub(super) enum Storage {
    #[default]
    Notes,
    /// Notes hold the records, and SQLite is to keep a copy.
    Copy(Result<Arc<BaseDefinition>, Arc<RecordIssue>>),
    Primary(Result<Arc<BaseDefinition>, Arc<RecordIssue>>),
    /// A declaration that cannot be served whatever the database says.
    Refused(Arc<RecordIssue>),
    /// The sidecar cannot be read; `records` is whether it still visibly speaks of a database.
    Unreadable {
        records: bool,
    },
}

/// What one base's files say, as last read.
#[derive(Debug, Default)]
pub(super) struct Stated {
    pub(super) storage: Storage,
    pub(super) id: HeldId,
    pub(super) folder: Option<Folder>,
    /// The template's vault-relative path, when one was resolved, so that a change to it is noticed.
    pub(super) template: Option<String>,
}

impl Stated {
    /// Whether the files declare SQLite the base's primary store.
    pub(super) const fn is_primary(&self) -> bool {
        matches!(self.storage, Storage::Primary(_))
    }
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

impl From<BaseToRead<'_>> for Stated {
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
        let mut stated = Self {
            folder,
            ..Self::default()
        };
        let sidecar = sidecar_of(base);
        if !vault.root.path().join(&sidecar).exists() {
            return stated;
        }
        let Some((text, exact)) = vault.text(&sidecar) else {
            stated.storage = Storage::Unreadable { records: false };
            return stated;
        };
        let parsed = FrontmatterDocument::try_from(text.as_str()).ok().filter(|_| exact);
        let Some(frontmatter) = parsed.map(|document| document.frontmatter().clone()) else {
            stated.storage = Storage::Unreadable {
                records: mentions_records(&text),
            };
            return stated;
        };
        stated.id = HeldId::from(&frontmatter);
        let copied = match StorageKeys::from(&frontmatter) {
            StorageKeys::Notes => return stated,
            StorageKeys::Unsupported => {
                stated.storage =
                    Storage::Refused(Arc::new(RecordIssue::SecondaryUnsupported { base: base.to_owned() }));
                return stated;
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
            Some(Ok(_)) => sqlite_base(vault, base, &frontmatter, stated.folder.as_ref()).map(|(sqlite, template)| {
                stated.template = Some(template);
                sqlite
            }),
        };
        stated.storage = match sqlite {
            // The events base refuses SQLite in either position.
            Err(issue @ RecordIssue::EventsUnsupported { .. }) => Storage::Refused(Arc::new(issue)),
            sqlite if copied => Storage::Copy(sqlite.map(Arc::new).map_err(Arc::new)),
            sqlite => Storage::Primary(sqlite.map(Arc::new).map_err(Arc::new)),
        };
        stated
    }
}

/// Whether a sidecar that cannot be parsed still visibly says that a database holds the base's records.
fn mentions_records(text: &str) -> bool {
    text.lines()
        .any(|line| line.starts_with(BASE_ID) || (line.starts_with("primary:") && line.contains("sqlite")))
}

/// What the sidecar's own storage keys settle before anything else is read.
enum StorageKeys {
    Notes,
    Copy,
    Unsupported,
    /// The sidecar names a primary store other than notes, which the sidecar codec then judges.
    Primary,
}

impl From<&Map<String, Value>> for StorageKeys {
    fn from(frontmatter: &Map<String, Value>) -> Self {
        let named = |key| frontmatter.get(key).map(Value::as_str);
        let database_is_primary = !matches!(named("primary"), None | Some(Some("notes")));
        match named("secondary") {
            None | Some(Some("none")) => {}
            Some(Some("notes")) if database_is_primary => {}
            Some(Some("sqlite")) if !database_is_primary => return Self::Copy,
            _ => return Self::Unsupported,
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
) -> Result<(BaseDefinition, String), RecordIssue> {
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
    let id = match HeldId::from(frontmatter) {
        HeldId::Absent => None,
        HeldId::Invalid => return Err(RecordIssue::InvalidBaseId { base: owned() }),
        HeldId::Valid(id) => Some(id),
    };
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
    Ok((
        BaseDefinition {
            base: owned(),
            columns,
            id,
            folder,
            assigned: sidecar.series().iter().any(|series| series.last_id() > 0),
            notes: sidecar.storage().secondary() == Some(DeclaredStore::Notes),
            numbers: sidecar
                .series()
                .iter()
                .map(|series| (series.prefix().to_owned(), series.last_id()))
                .collect(),
        },
        template,
    ))
}
