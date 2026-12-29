//! While a base's primary database cannot be used, no tool may take from the sidecar the id that names it, or call it
//! a copy: in a vault moved without its state there is no marker, and the sidecar is then all that says the notes are
//! not the records.

mod support;

use contextos_mcp::ContextOsServer;
use serde_json::{Value, json};
use support::record_lost::{database_path, noted};
use support::record_marked::{Fault, SIDECAR, called_a_copy, strip};
use support::record_notes::server;
use support::record_vault::{BoxError, RecordVault, book, call, ok};

/// The code and remediation of a call that must be refused.
async fn refusal(server: &ContextOsServer, name: &'static str, arguments: Value) -> Result<(String, String), BoxError> {
    let result = call(server, name, arguments).await?;
    let body = result.structured_content.unwrap_or(Value::Null);
    assert_eq!(result.is_error, Some(true), "{name} was not refused: {body}");
    let field = |field: &str| body[field].as_str().unwrap_or_default().to_owned();
    Ok((field("code"), field("remediation")))
}

/// The arguments of `fs_write_file` that replace the sidecar as it now is with `content`.
async fn replacing(server: &ContextOsServer, content: String) -> Result<Value, BoxError> {
    let held = ok(server, "fs_read_text_file", json!({"path": SIDECAR})).await?;
    Ok(json!({"path": SIDECAR, "content": content, "expected_hash": held["content_hash"]}))
}

fn without_id(vault: &RecordVault) -> Result<String, BoxError> {
    Ok(vault
        .file(SIDECAR)?
        .lines()
        .filter(|line| !line.starts_with("database_id"))
        .flat_map(|line| [line, "\n"])
        .collect())
}

/// Every tool write that would leave the sidecar no longer naming the database as the primary one.
fn writes(vault: &RecordVault) -> Result<Vec<(&'static str, Value)>, BoxError> {
    let id = vault.database_id(SIDECAR)?;
    let line = vault
        .file(SIDECAR)?
        .lines()
        .find(|line| line.starts_with("database_id"))
        .ok_or("no id")?
        .to_owned();
    Ok(vec![
        ("fs_write_file", json!({"path": SIDECAR, "content": without_id(vault)?})),
        (
            "fs_write_file",
            json!({"path": SIDECAR, "content": "No frontmatter.\n"}),
        ),
        (
            "fs_write_file",
            json!({"path": SIDECAR, "content": called_a_copy(vault)?}),
        ),
        (
            "fs_write_file",
            json!({"path": SIDECAR, "content": vault.file(SIDECAR)?.replace(&id, "0123456789abcdef0123456789abcdef")}),
        ),
        (
            "fs_edit_file",
            json!({"path": SIDECAR, "edits": [{"old_text": format!("{line}\n"), "new_text": ""}]}),
        ),
        (
            "frontmatter_update",
            json!({"path": SIDECAR, "patch": {"database_id": null}}),
        ),
        (
            "frontmatter_update",
            json!({"path": SIDECAR, "patch": {"database_role": "secondary"}}),
        ),
    ])
}

#[tokio::test]
async fn no_write_takes_the_id_of_a_database_that_cannot_be_used() -> Result<(), BoxError> {
    for marked in [false, true] {
        for fault in [Fault::Missing, Fault::Damaged] {
            let vault = noted().await?;
            let id = vault.database_id(SIDECAR)?;
            let database = database_path(&vault)?;
            if !marked {
                std::fs::remove_file(vault.marker(&id))?;
            }
            fault.put(&database)?;
            let server = server(&vault)?;
            let held = vault.file(SIDECAR)?;

            for (tool, mut arguments) in writes(&vault)? {
                if tool == "fs_write_file" {
                    let content = arguments["content"].as_str().unwrap_or_default().to_owned();
                    arguments = replacing(&server, content).await?;
                }
                let (code, remediation) = refusal(&server, tool, arguments.clone()).await?;
                assert_eq!(code, fault.code(), "{tool} {arguments}");
                assert_eq!(remediation.contains(".primary"), marked, "{remediation}");
                assert_eq!(vault.file(SIDECAR)?, held, "{tool} {arguments}");
            }
            // A write that leaves the id as it is goes on, warning only that the notes could not be looked after.
            let kept = json!({"path": SIDECAR, "patch": {"last_update": "t1"}});
            let result = call(&server, "frontmatter_update", kept).await?;
            assert_eq!(result.is_error, Some(false), "{result:?}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_write_is_refused_while_another_process_holds_the_database() -> Result<(), BoxError> {
    let vault = noted().await?;
    let server = server(&vault)?;
    let held = vault.file(SIDECAR)?;
    let write = replacing(&server, without_id(&vault)?).await?;
    let holder = Fault::Locked.put(&database_path(&vault)?)?;

    let (code, _) = refusal(&server, "fs_write_file", write).await?;

    assert_eq!(code, "records/database-busy");
    assert_eq!(vault.file(SIDECAR)?, held);
    drop(holder);
    Ok(())
}

#[tokio::test]
async fn the_id_of_a_database_that_can_be_used_may_be_written_away_since_it_is_found_again() -> Result<(), BoxError> {
    let vault = noted().await?;
    let id = vault.database_id(SIDECAR)?;
    let server = server(&vault)?;

    let write = replacing(&server, without_id(&vault)?).await?;
    ok(&server, "fs_write_file", write).await?;
    ok(&server, "base_record_create", book("next")).await?;

    assert_eq!(vault.database_id(SIDECAR)?, id);
    Ok(())
}

/// By hand, outside the tools, in a vault that has no marker, is how the records are given up.
#[tokio::test]
async fn an_id_removed_by_hand_where_there_is_no_marker_leaves_a_base_of_notes_to_be_taken_in() -> Result<(), BoxError>
{
    let vault = noted().await?;
    std::fs::remove_file(vault.marker(&vault.database_id(SIDECAR)?))?;
    std::fs::remove_file(database_path(&vault)?)?;
    strip(&vault, SIDECAR, "database_id")?;
    let server = server(&vault)?;

    let created = ok(&server, "base_record_create", book("next")).await?;

    assert_eq!(created["key"], json!("BOOK-003"));
    Ok(())
}

#[tokio::test]
async fn restoring_an_earlier_sidecar_over_a_lost_database_is_refused() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let mut config = RecordVault::config(vault.vault.path(), vault.state.path())?;
    config.vaults[0].git.enabled = true;
    let server = ContextOsServer::try_from(config)?;
    ok(&server, "git_init", json!({})).await?;
    server.flush_git()?;
    let repository = git2::Repository::open(vault.vault.path())?;
    let before_the_database = repository.head()?.peel_to_commit()?.id().to_string();
    ok(&server, "base_record_create", book("next")).await?;
    server.flush_git()?;
    std::fs::remove_file(database_path(&vault)?)?;
    let held = vault.file(SIDECAR)?;

    let request = json!({"path": SIDECAR, "ref": before_the_database});
    let (code, _) = refusal(&server, "git_restore", request).await?;

    assert_eq!(code, "records/database-missing");
    assert_eq!(vault.file(SIDECAR)?, held);
    Ok(())
}
