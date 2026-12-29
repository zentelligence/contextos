//! The writes to a sidecar that would part a base from the database holding its records.
//!
//! A sidecar's `database_id` finds the database, and `database_role: secondary` says it only copies the notes. A tool may
//! not give a primary database's sidecar another id, or call it a copy. It may drop the id only while the database can be
//! read and records this base's path as its owner, since it is then found again by that path. While a database cannot be
//! used, the sidecar may be all there is to say the notes are not the records: a vault moved without its state has no
//! marker.
//!
//! A sidecar that names the wrong database can be put right: it may be given the id of a database whose marker or
//! recorded owner is its base, provided the one it names is plainly not and the sidecar still declares sqlite.

use contextos_core::{VaultPath, WriteMutation};
use contextos_obsidian::FrontmatterDocument;
use contextos_records::{DatabaseId, DatabaseRole, PrimaryMarker, RecordsError, primaries};
use serde_json::{Map, Value};

use super::VaultRecords;
use super::declaration::{DATABASE_ID, DeclaringVault, HeldId, marked_copy, sidecar_of};
use super::error::RecordIssue;
use super::identity::holds;

/// What a sidecar says of its database: the id, and whether it calls that database a copy.
struct Naming {
    id: DatabaseId,
    copy: bool,
}

/// What a write would have the sidecar say of its database.
struct Submitted {
    /// The text's `database_id`.
    id: HeldId,
    copy: bool,
    /// Whether it says a database holds the base's records.
    sqlite: bool,
}

impl From<Option<FrontmatterDocument>> for Submitted {
    fn from(value: Option<FrontmatterDocument>) -> Self {
        let absent = Self {
            id: HeldId::Absent,
            copy: false,
            sqlite: false,
        };
        value.map_or(absent, |document| {
            let frontmatter = document.frontmatter();
            let id = match frontmatter.get(DATABASE_ID).filter(|value| !value.is_null()) {
                None => HeldId::Absent,
                Some(_) => id_of(frontmatter).map_or(HeldId::Invalid, HeldId::Valid),
            };
            Self {
                id,
                copy: marked_copy(frontmatter),
                sqlite: frontmatter.get("primary").and_then(Value::as_str) == Some("sqlite"),
            }
        })
    }
}

impl VaultRecords {
    /// Refuses a write to a sidecar that would part its base from a primary database.
    ///
    /// # Errors
    ///
    /// Returns [`RecordIssue::Parted`] for a database that can be read, [`RecordIssue::Unguarded`] with its own code
    /// for one that cannot, or why the markers cannot be read.
    pub(super) fn guard_sidecar(&self, request: &WriteMutation) -> Result<(), RecordIssue> {
        let path = &request.path;
        let Some((vault, held)) = self.named_by(path) else {
            return Ok(());
        };
        let submitted = Submitted::from(
            std::str::from_utf8(request.content.as_bytes())
                .ok()
                .and_then(|text| FrontmatterDocument::try_from(text).ok()),
        );
        let called_a_copy = submitted.copy && !held.copy;
        if matches!(&submitted.id, HeldId::Valid(id) if *id == held.id) && !called_a_copy {
            return Ok(());
        }
        let relative = path.portable_relative();
        let base = format!("{}.base", relative.strip_suffix(".md").unwrap_or(&relative));
        let has_base = vault.root.path().join(&base).is_file();
        let markers = primaries(vault.state_directory);
        let named = Named {
            vault,
            base: &base,
            markers: markers.as_deref().unwrap_or_default(),
        };
        // Without the markers neither database can be judged.
        let anothers = markers.is_ok() && named.anothers(&held.id);
        if let HeldId::Valid(id) = &submitted.id
            && *id != held.id
            && submitted.sqlite
            && anothers
            && named.may_take(id, submitted.copy)
        {
            return Ok(());
        }
        let own = if anothers {
            named.own().unwrap_or_else(|| held.id.clone())
        } else {
            held.id.clone()
        };
        let code = match vault.summary(&held.id) {
            Ok(Some(summary)) => {
                let recorded = summary.owner.base == base;
                let dropped = matches!(submitted.id, HeldId::Absent) && !called_a_copy;
                // A note with no base of its name, and none the database knows of, is no sidecar.
                if summary.role == DatabaseRole::Secondary || (recorded && dropped) || !(recorded || has_base) {
                    return Ok(());
                }
                let code = if dropped {
                    "records/database-unnamed"
                } else {
                    "records/database-primary"
                };
                return Err(RecordIssue::Parted {
                    base,
                    code,
                    own: own.as_ref().to_owned(),
                });
            }
            Ok(None) => RecordsError::Missing { base: base.clone() }.code(),
            Err(error) => error.code(),
        };
        let marker = markers?.iter().any(|marker| marker.id == held.id);
        // A copy that is gone is built again from the notes, unless a marker says it was more than a copy.
        if held.copy && !marker {
            return Ok(());
        }
        // A note that is no base's sidecar is not guarded for naming something.
        if !marker && !has_base {
            return Ok(());
        }
        Err(RecordIssue::Unguarded {
            base,
            code,
            marker,
            database: held.id.as_ref().to_owned(),
            own: own.as_ref().to_owned(),
        })
    }

    /// The database the note at `path` names, when it names one.
    fn named_by(&self, path: &VaultPath) -> Option<(DeclaringVault<'_>, Naming)> {
        let relative = path.portable_relative();
        if sidecar_of(&relative) != relative {
            return None;
        }
        let (vault, _) = self.vault(path.root_id())?;
        let (text, _) = vault.text(&relative)?;
        if !text.contains(DATABASE_ID) {
            return None;
        }
        let document = FrontmatterDocument::try_from(text.as_str()).ok()?;
        let id = id_of(document.frontmatter())?;
        let copy = marked_copy(document.frontmatter());
        Some((vault, Naming { id, copy }))
    }
}

/// The base a sidecar is of, with what the markers say.
#[derive(Clone, Copy)]
struct Named<'a> {
    vault: DeclaringVault<'a>,
    base: &'a str,
    markers: &'a [PrimaryMarker],
}

impl Named<'_> {
    /// Whether the database `id`, which the sidecar holds, is plainly not this base's own.
    fn anothers(self, id: &DatabaseId) -> bool {
        let Named { vault, base, markers } = self;
        let marked = markers.iter().find(|marker| marker.id == *id);
        if marked.is_some_and(|marker| marker.owner.base == base) {
            return false;
        }
        match vault.summary(id) {
            Ok(Some(summary)) if summary.owner.base == base => false,
            Ok(Some(summary)) => {
                let folder = || vault.declared_folder(base).map(|folder| folder.path);
                summary.role == DatabaseRole::Secondary
                    || holds(vault, &summary.owner.base, id)
                    // Left by a base that is gone. One of this folder that counted keys may be this base, renamed.
                    || (!summary.holds_records
                        && (!summary.counted_keys || folder().as_deref() != Some(summary.owner.folder.as_str())))
            }
            Ok(None) => marked.is_none_or(|marker| holds(vault, &marker.owner.base, id)),
            Err(_) => marked.is_some_and(|marker| holds(vault, &marker.owner.base, id)),
        }
    }

    /// Whether the sidecar may be given the database `id`: one marked for, or recording, this base. A primary is not
    /// to be called a copy.
    fn may_take(self, id: &DatabaseId, called_a_copy: bool) -> bool {
        let marked = self
            .markers
            .iter()
            .any(|marker| marker.id == *id && marker.owner.base == self.base);
        match self.vault.summary(id) {
            Ok(Some(summary)) => {
                (marked || summary.owner.base == self.base) && !(called_a_copy && summary.role == DatabaseRole::Primary)
            }
            _ => marked && !called_a_copy,
        }
    }

    /// The database that is the base's own: the one marked for it, or else the one recording it.
    fn own(self) -> Option<DatabaseId> {
        self.markers
            .iter()
            .find(|marker| marker.owner.base == self.base)
            .map(|marker| marker.id.clone())
            .or_else(|| self.vault.databases_owned_by(self.base).into_iter().next())
    }
}

fn id_of(frontmatter: &Map<String, Value>) -> Option<DatabaseId> {
    let text = frontmatter.get(DATABASE_ID)?.as_str()?;
    DatabaseId::try_from(text).ok()
}
