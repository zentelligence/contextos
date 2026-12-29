//! A base of records whose database is then lost or damaged, and what `doctor` and `doctor_resolve` say of it.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use contextos_mcp::ContextOsServer;
use serde_json::{Value, json};

use super::record_notes::{NOTES, server};
use super::record_vault::{BoxError, RecordVault, book, call, ok};

pub const BASE: &str = "memory/reading.base";
pub const FIRST: &str = "memory/reading/book-001.md";
pub const SECOND: &str = "memory/reading/book-002.md";

/// The reading base declared with `declaration`, holding two books with their notes, with no server left running.
pub async fn books(declaration: &str) -> Result<RecordVault, BoxError> {
    let vault = RecordVault::declared(declaration)?;
    let server = server(&vault)?;
    for state in ["next", "read"] {
        ok(&server, "base_record_create", book(state)).await?;
    }
    Ok(vault)
}

pub async fn noted() -> Result<RecordVault, BoxError> {
    books(NOTES).await
}

/// The one database of the vault.
pub fn database_path(vault: &RecordVault) -> Result<PathBuf, BoxError> {
    Ok(vault
        .state
        .path()
        .join("records")
        .join(format!("{}.sqlite", vault.database_id("memory/reading.md")?)))
}

pub fn lose(vault: &RecordVault) -> Result<(), BoxError> {
    Ok(std::fs::remove_file(database_path(vault)?)?)
}

pub const GARBAGE: &[u8] =
    b"this is not a database, and it is long enough that no header of one can be read from it at all";

pub fn damage(vault: &RecordVault) -> Result<(), BoxError> {
    Ok(std::fs::write(database_path(vault)?, GARBAGE)?)
}

/// Every file below `root` with its bytes, but for lock files.
pub fn files(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, BoxError> {
    let mut found = BTreeMap::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder)? {
            let path = entry?.path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_none_or(|extension| extension != "lock") {
                found.insert(path.clone(), std::fs::read(path)?);
            }
        }
    }
    Ok(found)
}

/// The files of the record databases and of any rebuild of one; the rest of the state is search's and changes as a
/// server runs.
pub fn record_state(vault: &RecordVault) -> Result<BTreeMap<PathBuf, Vec<u8>>, BoxError> {
    let mut found = BTreeMap::new();
    for folder in ["records", "rebuild"] {
        let folder = vault.state.path().join(folder);
        if folder.is_dir() {
            found.extend(files(&folder)?);
        }
    }
    Ok(found)
}

pub async fn structured(server: &ContextOsServer, name: &'static str, arguments: Value) -> Result<Value, BoxError> {
    let result = call(server, name, arguments).await?;
    let body = result.structured_content.unwrap_or(Value::Null);
    assert_eq!(result.is_error, Some(false), "{name}: {body}");
    Ok(body)
}

/// The record findings `doctor` reports, a pass that says all is well included.
pub async fn findings(server: &ContextOsServer) -> Result<Vec<Value>, BoxError> {
    let report = structured(server, "doctor", json!({})).await?;
    Ok(record_checks(&report))
}

pub fn record_checks(report: &Value) -> Vec<Value> {
    report["checks"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter(|check| {
            check["kind"]
                .as_str()
                .is_some_and(|kind| kind.starts_with("record_") && kind != "record_conformance")
        })
        .cloned()
        .collect()
}

/// The one record finding of `kind`.
pub async fn finding(server: &ContextOsServer, kind: &str) -> Result<Value, BoxError> {
    let all = findings(server).await?;
    let mut of_kind = all.iter().filter(|check| check["kind"] == kind);
    let found = of_kind.next().ok_or_else(|| format!("no {kind} finding in {all:?}"))?;
    assert!(of_kind.next().is_none(), "{all:?}");
    Ok(found.clone())
}

pub fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field].as_str().unwrap_or_default()
}

/// The outcomes of a `doctor_resolve` call that names the reading base.
pub async fn rebuild(server: &ContextOsServer, dry_run: bool) -> Result<Vec<Value>, BoxError> {
    resolve(server, json!({"path": BASE, "dry_run": dry_run})).await
}

pub async fn resolve(server: &ContextOsServer, arguments: Value) -> Result<Vec<Value>, BoxError> {
    let result = structured(server, "doctor_resolve", arguments).await?;
    Ok(result["outcomes"].as_array().cloned().unwrap_or_default())
}

/// The one outcome of naming the reading base, with whether it was resolved.
pub async fn rebuilt(server: &ContextOsServer) -> Result<(bool, String), BoxError> {
    let outcomes = rebuild(server, false).await?;
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    Ok((
        outcomes[0]["resolved"].as_bool().unwrap_or_default(),
        text(&outcomes[0], "message").to_owned(),
    ))
}
