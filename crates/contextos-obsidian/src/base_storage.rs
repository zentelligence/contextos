//! Where a base keeps its records, as its hand-authored sidecar declares with `primary` and `secondary`.
//!
//! ```yaml
//! primary: sqlite      # sqlite | notes, notes when omitted
//! secondary: notes     # sqlite | notes | none, none when omitted
//! template: '[[templates/reading]]'
//! ```

use serde_json::{Map, Value};

use crate::{BaseSidecarError, SeriesTemplates};

/// One place a base's records can be kept.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RecordStore {
    /// Markdown notes in the vault, one per record.
    #[default]
    Notes,
    /// Rows of the vault's one SQLite database, kept apart from the state directory, which may be deleted.
    Sqlite,
}

/// A base's record stores: the primary holds the records, and the secondary, when there is one, is rebuilt from it.
/// The two are always different stores.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RecordStorage {
    primary: RecordStore,
    secondary: Option<RecordStore>,
}

impl RecordStorage {
    /// Returns the store that holds the records.
    #[must_use]
    pub const fn primary(self) -> RecordStore {
        self.primary
    }

    /// Returns the store rebuilt from the primary, or `None` when the base keeps its records in one place.
    #[must_use]
    pub const fn secondary(self) -> Option<RecordStore> {
        self.secondary
    }

    /// Whether either store is SQLite, which needs a template declaring the table's columns.
    #[must_use]
    pub const fn uses_sqlite(self) -> bool {
        matches!(self.primary, RecordStore::Sqlite) || matches!(self.secondary, Some(RecordStore::Sqlite))
    }
}

/// A sidecar's frontmatter with the template declaration already read from it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RecordStorageInput<'a> {
    pub(crate) frontmatter: &'a Map<String, Value>,
    pub(crate) templates: &'a SeriesTemplates,
}

impl TryFrom<RecordStorageInput<'_>> for RecordStorage {
    type Error = BaseSidecarError;

    fn try_from(value: RecordStorageInput<'_>) -> Result<Self, Self::Error> {
        let primary = match value.frontmatter.get("primary") {
            None => RecordStore::default(),
            Some(declared) => match store_name(declared, "primary")? {
                "notes" => RecordStore::Notes,
                "sqlite" => RecordStore::Sqlite,
                _ => return Err(BaseSidecarError::UnknownPrimaryStore),
            },
        };
        let secondary = match value.frontmatter.get("secondary") {
            None => None,
            Some(declared) => match store_name(declared, "secondary")? {
                "none" => None,
                "notes" => Some(RecordStore::Notes),
                "sqlite" => Some(RecordStore::Sqlite),
                _ => return Err(BaseSidecarError::UnknownSecondaryStore),
            },
        };
        if secondary == Some(primary) {
            return Err(BaseSidecarError::SecondaryIsPrimary);
        }
        let storage = Self { primary, secondary };
        // One table holds every series, so its columns come from the one template every series follows.
        if storage.uses_sqlite() && value.templates.template_for(None).is_none() {
            return Err(BaseSidecarError::SqliteNeedsTemplate);
        }
        Ok(storage)
    }
}

fn store_name<'a>(declared: &'a Value, field: &'static str) -> Result<&'a str, BaseSidecarError> {
    declared.as_str().ok_or(BaseSidecarError::WrongFieldType { field })
}

#[cfg(test)]
#[path = "base_storage_test.rs"]
mod tests;
