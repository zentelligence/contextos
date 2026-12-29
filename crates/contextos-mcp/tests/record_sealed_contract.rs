//! A state directory may be configured inside the vault it serves. The databases in it are then files of the vault,
//! and closing any of them that was opened as a file would drop the locks SQLite holds on it, so no tool and no part
//! of the server opens, moves, or removes one.

mod resource_support;
mod support;

use std::path::Path;

use contextos_mcp::ContextOsServer;
use resource_support::connect;
use serde_json::json;
use support::record_vault::{BoxError, RecordVault, SQLITE, book, call, ok, refused};

/// A vault of one base of records that keeps its state in `state` inside itself, with one record.
async fn inside(git: bool) -> Result<(RecordVault, ContextOsServer, String), BoxError> {
    let vault = RecordVault::declared(SQLITE)?;
    let mut config = RecordVault::config(vault.vault.path(), Path::new("state"))?;
    config.vaults[0].git.enabled = git;
    config.vaults[0].git.destructive_delete = true;
    let server = ContextOsServer::try_from(config)?;
    ok(&server, "base_record_create", book("next")).await?;
    let id = vault.database_id("memory/reading.md")?;
    Ok((vault, server, format!("state/records/{id}.sqlite")))
}

#[tokio::test]
async fn no_tool_reaches_a_database_kept_inside_the_vault() -> Result<(), BoxError> {
    let (vault, server, database) = inside(false).await?;
    let held = std::fs::read(vault.path(&database))?;
    let marker = database.replace(".sqlite", ".primary");

    for (tool, arguments) in [
        ("fs_attach_file", json!({"path": database})),
        ("fs_read_text_file", json!({"path": marker})),
        ("fs_write_file", json!({"path": database, "content": "x"})),
        (
            "fs_write_file",
            json!({"path": "state/rebuild/records/a.sqlite", "content": "x"}),
        ),
        (
            "fs_write_file",
            json!({"path": database.to_uppercase(), "content": "x"}),
        ),
        ("fs_delete_file", json!({"path": database, "hard": true})),
        ("fs_delete_file", json!({"path": "state/records", "hard": true})),
        ("fs_delete_file", json!({"path": "state", "hard": true})),
        (
            "fs_move_file",
            json!({"source": database, "destination": "kept.sqlite"}),
        ),
        (
            "fs_move_file",
            json!({"source": "state/records", "destination": "kept"}),
        ),
        ("fs_move_file", json!({"source": "state", "destination": "kept"})),
    ] {
        assert_eq!(
            refused(&server, tool, arguments.clone()).await?,
            "path/sealed",
            "{arguments}"
        );
    }

    assert_eq!(std::fs::read(vault.path(&database))?, held);
    assert!(vault.path(&marker).is_file());
    // The rest of the state directory is as reachable as it was.
    ok(
        &server,
        "fs_write_file",
        json!({"path": "state/note.md", "content": "A.\n"}),
    )
    .await?;
    ok(&server, "base_record_create", book("done")).await?;
    Ok(())
}

#[tokio::test]
async fn git_does_not_take_up_a_database_kept_inside_the_vault() -> Result<(), BoxError> {
    let (vault, server, database) = inside(true).await?;

    ok(&server, "git_init", json!({})).await?;
    ok(&server, "base_record_create", book("done")).await?;
    ok(&server, "git_commit", json!({"message": "records"})).await?;

    let repository = git2::Repository::open(vault.vault.path())?;
    let tree = repository.head()?.peel_to_tree()?;
    assert!(tree.get_path(Path::new("memory/reading.base")).is_ok());
    assert!(tree.get_path(Path::new(&database)).is_err(), "{database} was committed");
    Ok(())
}

#[tokio::test]
async fn the_resources_of_a_vault_leave_out_a_database_kept_inside_it() -> Result<(), BoxError> {
    let vault = RecordVault::declared(SQLITE)?;
    let mut config = RecordVault::config(vault.vault.path(), Path::new("state"))?;
    config.vaults[0].resources_list_include = vec!["**/*".to_owned()];
    let server = ContextOsServer::try_from(config)?;
    ok(&server, "base_record_create", book("next")).await?;

    let info = call(&server, "vault_info", json!({})).await?;
    assert_eq!(info.is_error, Some(false), "{:?}", info.structured_content);
    let (mut client, task) = connect(server).await?;
    let listed = client.list_resources(None).await?;
    let names: Vec<&str> = listed.resources.iter().map(|resource| resource.name.as_str()).collect();

    assert!(names.contains(&"memory/reading.base"), "{names:?}");
    assert!(!names.iter().any(|name| name.starts_with("state/records")), "{names:?}");
    client.close().await?;
    task.await??;
    Ok(())
}
