//! The reading base moving from notes to SQLite: a copy kept beside its notes, and what the database holds.
#![allow(dead_code)]

use contextos_obsidian::FrontmatterDocument;
use contextos_records::{Access, BaseId, BaseRole, RecordColumns, StoredRecord, VaultDatabase};
use serde_json::{Map, Value, json};

use super::record_vault::{BoxError, RecordVault, sidecar};

pub const COPIED: &str = "secondary: sqlite\ntemplate: '[[templates/reading]]'\n";
pub const SIDECAR: &str = "memory/reading.md";

/// A note as a person might have written it: its own field order, a date of its own, and a body.
pub fn written(id: &str, state: &str) -> String {
    format!("---\nstate: {state}\ntitle: The {id} one\nid: {id}\ncreated: 2020-02-03\npages: 7\n---\nBody of {id}.\n")
}

/// The reading base with `declaration` and the series counter at `counter`, holding `notes`.
pub fn holding(declaration: &str, counter: u64, notes: &[(&str, &str)]) -> Result<RecordVault, BoxError> {
    let vault = RecordVault::declared(declaration)?;
    vault.put(SIDECAR, &sidecar(counter, declaration))?;
    for (path, text) in notes {
        vault.put(path, text)?;
    }
    Ok(vault)
}

/// Changes the reading base's sidecar as anything outside the server would.
pub fn declare(vault: &RecordVault, from: &str, to: &str) -> Result<(), BoxError> {
    let held = vault.file(SIDECAR)?;
    let changed = held.replace(from, to);
    assert_ne!(held, changed, "{held}");
    vault.put(SIDECAR, &changed)
}

/// Declares the reading base's records kept in SQLite, with `secondary`.
pub fn promote(vault: &RecordVault, secondary: &str) -> Result<(), BoxError> {
    declare(
        vault,
        "secondary: sqlite",
        &format!("primary: sqlite\nsecondary: {secondary}"),
    )
}

/// The id the reading base's sidecar holds.
pub fn base_id(vault: &RecordVault) -> Result<BaseId, BoxError> {
    Ok(BaseId::try_from(vault.base_id(SIDECAR)?.as_str())?)
}

/// What the database is to the reading base.
pub fn role(vault: &RecordVault) -> Result<BaseRole, BoxError> {
    Ok(database(vault)?
        .base_with_id(&base_id(vault)?)?
        .ok_or("no row for the base")?
        .base
        .role)
}

/// The vault's database, opened as the test's own.
pub fn database(vault: &RecordVault) -> Result<VaultDatabase, BoxError> {
    Ok(VaultDatabase::open(vault.sqlite.path(), Access::Change)?)
}

/// The columns the reading base's template declares.
pub fn columns() -> Result<RecordColumns, BoxError> {
    let template = json!({"columns": {
        "state": {"type": "text", "required": true},
        "pages": {"type": "integer"},
        "authors": {"type": "list"},
        "due": {"type": "date"},
    }});
    Ok(RecordColumns::try_from(template.as_object().ok_or("not a map")?)?)
}

/// The record the database holds of the reading base at `path`.
pub fn stored(vault: &RecordVault, path: &str) -> Result<StoredRecord, BoxError> {
    Ok(database(vault)?.records_of(&base_id(vault)?, &columns()?)?.get(path)?)
}

/// The highest number the database has counted under the reading base's prefix.
pub fn last_key(vault: &RecordVault) -> Result<u64, BoxError> {
    last_key_of(vault, "BOOK")
}

/// The highest number the database has counted under `prefix` for the reading base.
pub fn last_key_of(vault: &RecordVault, prefix: &str) -> Result<u64, BoxError> {
    Ok(database(vault)?
        .records_of(&base_id(vault)?, &columns()?)?
        .last_key(prefix)?)
}

/// The paths the database holds a record of the reading base at.
pub fn held(vault: &RecordVault) -> Result<Vec<String>, BoxError> {
    Ok(database(vault)?.record_paths(&base_id(vault)?)?)
}

/// The fields and body of note text.
pub fn parts(text: &str) -> Result<(Map<String, Value>, String), BoxError> {
    let document = FrontmatterDocument::try_from(text)?;
    Ok((document.frontmatter().clone(), document.body().to_owned()))
}
