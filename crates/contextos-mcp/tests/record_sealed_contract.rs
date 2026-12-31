//! A vault's database may be kept inside the vault. `bases.sqlite` and everything beside it that begins with that name
//! are then files of the vault, and closing one opened as a file would drop the locks SQLite holds on it, so no tool
//! and no part of the server opens, moves, or removes one.

mod resource_support;
mod support;

use std::path::Path;

use contextos_mcp::ContextOsServer;
use resource_support::connect;
use serde_json::json;
use support::record_vault::{BoxError, RecordVault, SQLITE, book, call, ok, refused};

const DATABASE: &str = "data/bases.sqlite";
const BESIDE: &str = "data/bases.sqlite.damaged-20260101T000000Z";

/// A vault of one base of records that keeps its database in `data` inside itself, with one record.
async fn inside(git: bool) -> Result<(RecordVault, ContextOsServer), BoxError> {
    let vault = RecordVault::declared(SQLITE)?;
    let mut config = RecordVault::config(vault.vault.path(), vault.state.path(), Path::new("data"))?;
    config.vaults[0].git.enabled = git;
    config.vaults[0].git.destructive_delete = true;
    let server = ContextOsServer::try_from(config)?;
    ok(&server, "base_record_create", book("next")).await?;
    vault.put(BESIDE, "kept aside")?;
    Ok((vault, server))
}

#[tokio::test]
async fn no_tool_reaches_a_database_kept_inside_the_vault_by_any_spelling_of_its_name() -> Result<(), BoxError> {
    let (vault, server) = inside(false).await?;
    let held = std::fs::read(vault.path(DATABASE))?;

    for (tool, arguments) in [
        ("fs_attach_file", json!({"path": DATABASE})),
        ("fs_read_text_file", json!({"path": BESIDE})),
        ("fs_write_file", json!({"path": DATABASE, "content": "x"})),
        (
            "fs_write_file",
            json!({"path": "data/bases.sqlite-journal", "content": "x"}),
        ),
        ("fs_write_file", json!({"path": "data/BASES.SQLite", "content": "x"})),
        (
            "fs_write_file",
            json!({"path": "DATA/Bases.sqlite.rebuild", "content": "x"}),
        ),
        ("fs_delete_file", json!({"path": DATABASE, "hard": true})),
        ("fs_delete_file", json!({"path": "data", "hard": true})),
        (
            "fs_move_file",
            json!({"source": DATABASE, "destination": "kept.sqlite"}),
        ),
        ("fs_move_file", json!({"source": "data", "destination": "kept"})),
    ] {
        assert_eq!(
            refused(&server, tool, arguments.clone()).await?,
            "path/sealed",
            "{arguments}"
        );
    }

    assert_eq!(std::fs::read(vault.path(DATABASE))?, held);
    assert_eq!(vault.file(BESIDE)?, "kept aside");
    // Everything else in the folder is as reachable as it was.
    for path in ["data/note.md", "data/bases.md"] {
        ok(&server, "fs_write_file", json!({"path": path, "content": "A.\n"})).await?;
    }
    ok(&server, "base_record_create", book("done")).await?;
    Ok(())
}

#[tokio::test]
async fn git_does_not_take_up_a_database_kept_inside_the_vault() -> Result<(), BoxError> {
    let (vault, server) = inside(true).await?;

    ok(&server, "git_init", json!({})).await?;
    ok(&server, "base_record_create", book("done")).await?;
    ok(&server, "git_commit", json!({"message": "records"})).await?;

    let repository = git2::Repository::open(vault.vault.path())?;
    let tree = repository.head()?.peel_to_tree()?;
    assert!(tree.get_path(Path::new("memory/reading.base")).is_ok());
    for sealed in [DATABASE, BESIDE] {
        assert!(tree.get_path(Path::new(sealed)).is_err(), "{sealed} was committed");
    }
    Ok(())
}

#[tokio::test]
async fn the_resources_of_a_vault_leave_out_a_database_kept_inside_it() -> Result<(), BoxError> {
    let vault = RecordVault::declared(SQLITE)?;
    let mut config = RecordVault::config(vault.vault.path(), vault.state.path(), Path::new("data"))?;
    config.vaults[0].resources_list_include = vec!["**/*".to_owned()];
    let server = ContextOsServer::try_from(config)?;
    ok(&server, "base_record_create", book("next")).await?;

    let info = call(&server, "vault_info", json!({})).await?;
    assert_eq!(info.is_error, Some(false), "{:?}", info.structured_content);
    let (mut client, task) = connect(server).await?;
    let listed = client.list_resources(None).await?;
    let names: Vec<&str> = listed.resources.iter().map(|resource| resource.name.as_str()).collect();

    assert!(names.contains(&"memory/reading.base"), "{names:?}");
    assert!(!names.iter().any(|name| name.starts_with("data/bases")), "{names:?}");
    client.close().await?;
    task.await??;
    Ok(())
}
