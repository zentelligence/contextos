//! What one base declares about where its records are kept, read from its `.base` file, its sidecar, and, for a base
//! that keeps them in SQLite, the template that declares their columns.

use std::path::Path;
use std::sync::Arc;

use contextos_core::{VaultPath, VaultPathInput, VaultRoot, VaultSet};
use contextos_fs::{AttachmentRequest, Filesystem};
use contextos_obsidian::{
    BaseDocument, BaseSidecar, BaseSidecarError, FrontmatterDocument, RecordStore as DeclaredStore, RecordsFolder,
    records_folder,
};
use contextos_records::{RecordColumns, database_file};
use serde_json::{Map, Value};

use super::error::RecordIssue;
use crate::tools::base_record_template::{TemplateProblem, TemplateReader, TemplateSpec, TemplateVault};

/// The sidecar key the server stamps once it has created a base's database.
pub(super) const DATABASE_CREATED: &str = "database_created";

/// One vault's files as declarations are read from them: the plain files, never the records.
#[derive(Clone, Copy)]
pub(super) struct DeclaringVault<'a> {
    pub(super) files: &'a Filesystem,
    pub(super) roots: &'a VaultSet,
    pub(super) root: &'a VaultRoot,
    pub(super) state_directory: &'a Path,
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
    fn text(&self, relative: &str) -> Option<(String, bool)> {
        let path = self.path(relative)?;
        let bytes = self.files.read_attachment(&AttachmentRequest { path }).ok()?.bytes;
        let text = String::from_utf8_lossy(&bytes);
        let exact = matches!(text, std::borrow::Cow::Borrowed(_));
        Some((text.into_owned(), exact))
    }

    fn database_exists(&self, base: &str) -> bool {
        database_file(self.state_directory, base).try_exists().unwrap_or(true)
    }
}

/// The folder a base's filters confine its records to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Folder {
    pub(super) path: String,
    pub(super) includes_subfolders: bool,
}

impl Folder {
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
    /// The `.base` file's vault-relative path, which also names its database.
    pub(super) base: String,
    pub(super) columns: RecordColumns,
    /// Whether the sidecar says a database has been created for this base.
    pub(super) stamped: bool,
    /// Whether the sidecar counts any record written before there was a database.
    pub(super) assigned: bool,
    /// Whether every record is also written as a note at its path.
    pub(super) notes: bool,
}

/// Where a base keeps its records.
#[derive(Clone, Debug)]
pub(super) enum Declaration {
    /// In notes, as every base that declares nothing else does.
    Notes,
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
            Some(Ok(document)) => records_folder(document.definition().get("filters")).map(|folder| Folder {
                path: folder.path.to_owned(),
                includes_subfolders: folder.includes_subfolders,
            }),
            // A definition that no longer reads keeps claiming the folder it last named.
            _ => previous_folder,
        };
        let mut declared = Self {
            declaration: Declaration::Notes,
            folder,
            template: None,
        };
        let sidecar = sidecar_of(base);
        if !vault.root.path().join(&sidecar).exists() {
            return declared;
        }
        let unreadable =
            || Declaration::Unusable(Arc::new(RecordIssue::UnreadableDeclaration { base: base.to_owned() }));
        let Some((text, exact)) = vault.text(&sidecar) else {
            if vault.database_exists(base) {
                declared.declaration = unreadable();
            }
            return declared;
        };
        let parsed = FrontmatterDocument::try_from(text.as_str()).ok().filter(|_| exact);
        let Some(frontmatter) = parsed.map(|document| document.frontmatter().clone()) else {
            if mentions_records(&text) || vault.database_exists(base) {
                declared.declaration = unreadable();
            }
            return declared;
        };
        match StorageKeys::from(&frontmatter) {
            StorageKeys::Notes => return declared,
            StorageKeys::Refused(refusal) => {
                declared.declaration = Declaration::Unusable(Arc::new(refusal.issue(base)));
                return declared;
            }
            StorageKeys::Primary => {}
        }
        declared.declaration = match definition {
            None => unreadable(),
            Some(Err(source)) => Declaration::Unusable(Arc::new(RecordIssue::Definition {
                base: base.to_owned(),
                source,
            })),
            Some(Ok(_)) => match sqlite_base(vault, base, &frontmatter, declared.folder.as_ref()) {
                Ok((sqlite, template)) => {
                    declared.template = Some(template);
                    Declaration::Sqlite(Arc::new(sqlite))
                }
                Err(issue) => Declaration::Unusable(Arc::new(issue)),
            },
        };
        declared
    }
}

/// Whether a sidecar that cannot be parsed still visibly says something about a record database.
fn mentions_records(text: &str) -> bool {
    text.lines().any(|line| {
        line.starts_with(DATABASE_CREATED)
            || ((line.starts_with("primary:") || line.starts_with("secondary:")) && line.contains("sqlite"))
    })
}

/// What the sidecar's own storage keys settle before anything else is read.
enum StorageKeys {
    Notes,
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
            _ => return Self::Refused(Refusal::Secondary),
        }
        if database_is_primary {
            return Self::Primary;
        }
        if frontmatter.contains_key(DATABASE_CREATED) {
            return Self::Refused(Refusal::PrimaryChanged);
        }
        Self::Notes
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
    // The sidecar codec has accepted the store names, so this is SQLite; anything else is not served as SQLite.
    if sidecar.storage().primary() != DeclaredStore::Sqlite {
        return Err(RecordIssue::UnreadableDeclaration { base: owned() });
    }
    if base == crate::events_folder::EVENTS_BASE && frontmatter.contains_key("event_kinds") {
        return Err(RecordIssue::EventsUnsupported { base: owned() });
    }
    if folder.is_none() {
        return Err(RecordIssue::NoFolder { base: owned() });
    }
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
        SqliteBase {
            base: owned(),
            columns,
            stamped: frontmatter.contains_key(DATABASE_CREATED),
            assigned: sidecar.series().iter().any(|series| series.last_id() > 0),
            notes: sidecar.storage().secondary() == Some(DeclaredStore::Notes),
        },
        template,
    ))
}
