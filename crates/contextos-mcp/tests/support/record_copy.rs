//! The reading base moving from notes to SQLite: a copy kept beside its notes, and what the database holds.
#![allow(dead_code)]

use contextos_obsidian::FrontmatterDocument;
use contextos_records::{
    DatabaseId, DatabaseRole, Owner, RecordColumns, RecordDatabase, SqliteRecords, database_summary,
};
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
pub fn database_id(vault: &RecordVault) -> Result<DatabaseId, BoxError> {
    Ok(DatabaseId::try_from(vault.database_id(SIDECAR)?.as_str())?)
}

pub fn role(vault: &RecordVault) -> Result<DatabaseRole, BoxError> {
    Ok(database_summary(vault.state.path(), &database_id(vault)?)?
        .ok_or("no database")?
        .role)
}

/// The database of the reading base, opened as the test's own.
pub fn database(vault: &RecordVault) -> Result<SqliteRecords, BoxError> {
    let template = json!({"columns": {
        "state": {"type": "text", "required": true},
        "pages": {"type": "integer"},
        "authors": {"type": "list"},
        "due": {"type": "date"},
    }});
    let columns = RecordColumns::try_from(template.as_object().ok_or("not a map")?)?;
    Ok(SqliteRecords::open(RecordDatabase {
        state_directory: vault.state.path().to_path_buf(),
        id: database_id(vault)?,
        owner: Owner {
            base: "memory/reading.base".to_owned(),
            folder: "memory/reading".to_owned(),
            includes_subfolders: true,
        },
        columns,
        role: DatabaseRole::Secondary,
    })?)
}

/// The paths the database holds a record at.
pub fn held(vault: &RecordVault) -> Result<Vec<String>, BoxError> {
    Ok(database(vault)?
        .entries()?
        .into_iter()
        .map(|entry| entry.path)
        .collect())
}

/// The fields and body of note text.
pub fn parts(text: &str) -> Result<(Map<String, Value>, String), BoxError> {
    let document = FrontmatterDocument::try_from(text)?;
    Ok((document.frontmatter().clone(), document.body().to_owned()))
}
