//! The reading base with generated notes, and what the note contract tests assert about them.
#![allow(dead_code)]

use contextos_mcp::ContextOsServer;
use serde_json::{Value, json};

use super::record_vault::{BoxError, RecordVault, call, ok};

pub const NOTES: &str = "primary: sqlite\nsecondary: notes\ntemplate: '[[templates/reading]]'\n";
pub const WITHOUT_NOTES: &str = "primary: sqlite\nsecondary: none\ntemplate: '[[templates/reading]]'\n";
pub const FIRST: &str = "memory/reading/book-001.md";
pub const SECOND: &str = "memory/reading/book-002.md";

/// A server over the vault that allows a delete to bypass the trash.
pub fn server(vault: &RecordVault) -> Result<ContextOsServer, BoxError> {
    let mut config = RecordVault::config(vault.vault.path(), vault.state.path())?;
    config.vaults[0].git.destructive_delete = true;
    Ok(ContextOsServer::try_from(config)?)
}

/// Changes what the reading base's sidecar declares, keeping the stamp the server has added.
pub fn redeclare(vault: &RecordVault, from: &str, to: &str) -> Result<(), BoxError> {
    let held = vault.file("memory/reading.md")?;
    let changed = held.replace(from, to);
    assert_ne!(held, changed, "{held}");
    vault.put("memory/reading.md", &changed)
}

/// What a read of the record at `path` returns.
pub async fn read(server: &ContextOsServer, path: &str) -> Result<String, BoxError> {
    let body = ok(server, "fs_read_text_file", json!({"path": path})).await?;
    Ok(body["content"].as_str().unwrap_or_default().to_owned())
}

/// The warning codes of a call that must succeed, each warning naming `path`.
pub async fn warned(
    server: &ContextOsServer,
    name: &'static str,
    arguments: Value,
    path: &str,
) -> Result<Vec<String>, BoxError> {
    let result = call(server, name, arguments).await?;
    let body = result.structured_content.unwrap_or(Value::Null);
    assert_eq!(result.is_error, Some(false), "{name}: {body}");
    Ok(body["warnings"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|warning| {
            let text = warning.as_str().unwrap_or_default();
            assert!(text.contains(path), "{text}");
            text.split_once(": ").map_or(text, |(code, _)| code).to_owned()
        })
        .collect())
}

/// Sets the pages of the record at `path`.
pub fn paged(path: &str, pages: u64) -> Value {
    json!({"path": path, "patch": {"pages": pages}})
}
