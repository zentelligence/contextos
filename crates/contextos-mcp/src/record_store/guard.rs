//! The writes to a sidecar that would part a base from the records the database holds for it.
//!
//! A sidecar's `base_id` leads to the base's row. A tool may not change or remove that of a base whose primary store
//! the database is, and while the database cannot be read, may not have the sidecar stop declaring it one: the sidecar
//! may then be all there is to say the notes are not the records.
//!
//! A sidecar that names the wrong row can be put right: it may be given the id of the row recorded at its base's path,
//! provided the one it holds is plainly not the base's own.

use contextos_core::WriteMutation;
use contextos_obsidian::FrontmatterDocument;
use contextos_records::{BaseId, BaseRole, RegisteredBase};
use serde_json::Value;

use super::VaultRecords;
use super::catalogue::Concern;
use super::declaration::{BASE_ID, DeclaringVault, HeldId, sidecar_of};
use super::error::RecordIssue;
use super::identity::holds;
use super::ownership::Register;

/// What a sidecar, as it is or as a write would leave it, says of its base's records.
#[derive(Default)]
struct Says {
    id: HeldId,
    /// Whether it declares SQLite the primary store.
    primary: bool,
}

impl From<&str> for Says {
    fn from(text: &str) -> Self {
        FrontmatterDocument::try_from(text).map_or_else(
            |_| Self::default(),
            |document| Self {
                id: HeldId::from(document.frontmatter()),
                primary: document.frontmatter().get("primary").and_then(Value::as_str) == Some("sqlite"),
            },
        )
    }
}

impl VaultRecords {
    /// Refuses a write to a sidecar that would part its base from the records the database holds.
    ///
    /// # Errors
    ///
    /// Returns [`RecordIssue::BaseIdChanged`] or [`RecordIssue::PrimaryChanged`].
    pub(super) fn guard_sidecar(&self, request: &WriteMutation) -> Result<(), RecordIssue> {
        let relative = request.path.portable_relative();
        if sidecar_of(&relative) != relative {
            return Ok(());
        }
        let root = request.path.root_id();
        let Some((vault, _)) = self.vault(root) else {
            return Ok(());
        };
        let Some((text, _)) = vault.text(&relative).filter(|(text, _)| text.contains(BASE_ID)) else {
            return Ok(());
        };
        let held = Says::from(text.as_str());
        let Some(id) = held.id.valid() else {
            return Ok(());
        };
        let submitted = Says::from(std::str::from_utf8(request.content.as_bytes()).unwrap_or_default());
        let kept = submitted.id.valid() == Some(id);
        if kept && (submitted.primary || !held.primary) {
            return Ok(());
        }
        let base = format!("{}.base", relative.strip_suffix(".md").unwrap_or(&relative));
        let has_base = vault.root.path().join(&base).is_file();
        let register = self.judged(root, Concern::Path(&base))?.0;
        let rows = match &register {
            Register::Rows(rows) => Some(rows),
            Register::Absent | Register::Unusable(_) => None,
        };
        let row = rows.and_then(|rows| rows.iter().find(|row| row.id == *id));
        let primary = held.primary || row.is_some_and(|row| row.role == BaseRole::Primary);
        // A note that is no base's sidecar, and that no row knows of, is not guarded for naming something.
        if !primary || (!has_base && row.is_none()) {
            return Ok(());
        }
        if kept {
            // With the database there to say the records are its own, the refusal comes when they are asked for.
            return if rows.is_some() {
                Ok(())
            } else {
                Err(RecordIssue::PrimaryChanged { base })
            };
        }
        let holds_records = |id: &BaseId| self.holds_records(root, id);
        let claim = Claimed {
            vault,
            base: &base,
            held: id,
            holds_records: &holds_records,
        };
        let anothers = rows.is_some_and(|rows| claim.is_anothers(rows));
        let repairs = submitted.primary
            && anothers
            && submitted.id.valid().is_some_and(|new| {
                rows.is_some_and(|rows| rows.iter().any(|row| row.id == *new && row.location.path == base))
            });
        if repairs {
            return Ok(());
        }
        let own = claim.own(&register);
        Err(RecordIssue::BaseIdChanged { base, own })
    }
}

/// The id a sidecar holds, weighed against the register.
struct Claimed<'a> {
    vault: DeclaringVault<'a>,
    base: &'a str,
    held: &'a BaseId,
    holds_records: &'a dyn Fn(&BaseId) -> bool,
}

impl Claimed<'_> {
    /// Whether the id held is plainly not that of the base: it is not registered, or it is recorded at another path
    /// where a base still holds it, or while another row at this path holds records.
    fn is_anothers(&self, rows: &[RegisteredBase]) -> bool {
        rows.iter().find(|row| row.id == *self.held).is_none_or(|row| {
            row.location.path != self.base
                && (holds(self.vault, &row.location.path, self.held)
                    || rows
                        .iter()
                        .any(|here| here.location.path == self.base && (self.holds_records)(&here.id)))
        })
    }

    /// The id that is the base's own: that of the row recorded at its path when the one held is another base's.
    fn own(&self, register: &Register) -> String {
        let Register::Rows(rows) = register else {
            return self.held.as_ref().to_owned();
        };
        let anothers = self.is_anothers(rows);
        rows.iter()
            .find(|row| anothers && row.location.path == self.base)
            .map_or_else(|| self.held.as_ref().to_owned(), |row| row.id.as_ref().to_owned())
    }
}
