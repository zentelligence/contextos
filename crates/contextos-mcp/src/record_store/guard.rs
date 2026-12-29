//! The write that would leave no trace of which database holds a base's records, refused while that database cannot be
//! used.
//!
//! A sidecar's `database_id` finds the database, and `database_role: secondary` says it only copies the notes. While a
//! primary database can be used it says for itself what it is, and is found again by the path of its base, so the
//! sidecar may be written freely. While it cannot, the sidecar may be all there is: a vault moved without its state
//! has no marker.

use contextos_core::{VaultPath, WriteMutation};
use contextos_obsidian::FrontmatterDocument;
use contextos_records::{DatabaseId, RecordsError, database_summary, primaries};
use serde_json::{Map, Value};

use super::VaultRecords;
use super::declaration::{DATABASE_ID, DeclaringVault, marked_copy, sidecar_of};
use super::error::RecordIssue;

/// What a sidecar says of its database: the id, and whether it calls that database a copy.
struct Naming {
    id: DatabaseId,
    copy: bool,
}

impl VaultRecords {
    /// Refuses a write to a sidecar naming a primary database that cannot be used, when the new text drops or changes
    /// the id or calls the database a copy.
    ///
    /// # Errors
    ///
    /// Returns [`RecordIssue::Unguarded`] with the database's own code, or why the markers cannot be read.
    pub(super) fn guard_sidecar(&self, request: &WriteMutation) -> Result<(), RecordIssue> {
        let path = &request.path;
        let Some((vault, held)) = self.named_by(path) else {
            return Ok(());
        };
        let submitted = std::str::from_utf8(request.content.as_bytes())
            .ok()
            .and_then(|text| FrontmatterDocument::try_from(text).ok());
        let kept = submitted.is_some_and(|document| {
            let frontmatter = document.frontmatter();
            id_of(frontmatter).as_ref() == Some(&held.id) && (held.copy || !marked_copy(frontmatter))
        });
        if kept {
            return Ok(());
        }
        let relative = path.portable_relative();
        let base = format!("{}.base", relative.strip_suffix(".md").unwrap_or(&relative));
        let code = match database_summary(vault.state_directory, &held.id) {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => RecordsError::Missing { base: base.clone() }.code(),
            Err(error) => error.code(),
        };
        let marker = primaries(vault.state_directory)?
            .iter()
            .any(|marker| marker.id == held.id);
        // A copy that is gone is built again from the notes, unless a marker says it was more than a copy.
        if held.copy && !marker {
            return Ok(());
        }
        // A note that is no base's sidecar is not guarded for naming something.
        if !marker && !vault.root.path().join(&base).is_file() {
            return Ok(());
        }
        Err(RecordIssue::Unguarded { base, code, marker })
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

fn id_of(frontmatter: &Map<String, Value>) -> Option<DatabaseId> {
    let text = frontmatter.get(DATABASE_ID)?.as_str()?;
    DatabaseId::try_from(text).ok()
}
