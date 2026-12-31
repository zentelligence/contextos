//! No tool may take from a primary base's sidecar the id that leads to its records, or change it, and while the
//! database cannot be used none may have the sidecar stop declaring SQLite: the sidecar may then be all that says the
//! notes are not the records.

mod support;

use contextos_mcp::ContextOsServer;
use serde_json::{Value, json};
use support::record_lost::noted;
use support::record_marked::{Fault, SIDECAR, strip};
use support::record_notes::server;
use support::record_vault::{BoxError, RecordVault, SQLITE, book, call, ok, sidecar};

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
        .filter(|line| !line.starts_with("base_id"))
        .flat_map(|line| [line, "\n"])
        .collect())
}

/// Every tool write that would leave the sidecar no longer naming the records, and the code of its refusal.
fn writes(vault: &RecordVault) -> Result<Vec<(&'static str, Value, &'static str)>, BoxError> {
    let id = vault.base_id(SIDECAR)?;
    let line = vault
        .file(SIDECAR)?
        .lines()
        .find(|line| line.starts_with("base_id"))
        .ok_or("no id")?
        .to_owned();
    let changed = "records/base-id-changed";
    Ok(vec![
        (
            "fs_write_file",
            json!({"path": SIDECAR, "content": without_id(vault)?}),
            changed,
        ),
        (
            "fs_write_file",
            json!({"path": SIDECAR, "content": "No frontmatter.\n"}),
            changed,
        ),
        (
            "fs_write_file",
            json!({"path": SIDECAR, "content": vault.file(SIDECAR)?.replace(&id, "0123456789abcdef0123456789abcdef")}),
            changed,
        ),
        (
            "fs_edit_file",
            json!({"path": SIDECAR, "edits": [{"old_text": format!("{line}\n"), "new_text": ""}]}),
            changed,
        ),
        (
            "frontmatter_update",
            json!({"path": SIDECAR, "patch": {"base_id": null}}),
            changed,
        ),
        (
            "frontmatter_update",
            json!({"path": SIDECAR, "patch": {"primary": null, "secondary": null}}),
            "records/primary-changed",
        ),
    ])
}

#[tokio::test]
async fn no_write_parts_a_base_from_records_whose_database_cannot_be_used() -> Result<(), BoxError> {
    for fault in [Fault::Missing, Fault::Damaged, Fault::Locked] {
        let vault = noted().await?;
        let server = server(&vault)?;
        let held = vault.file(SIDECAR)?;
        let writes = writes(&vault)?;
        let replaced = replacing(&server, String::new()).await?;
        let (server, holder) = fault.put_under(&vault, server, support::record_notes::server)?;

        for (tool, mut arguments, expected) in writes {
            if tool == "fs_write_file" {
                arguments["expected_hash"] = replaced["expected_hash"].clone();
            }
            let (code, remediation) = refusal(&server, tool, arguments.clone()).await?;
            assert_eq!(code, expected, "{fault:?} {tool} {arguments}");
            if expected == "records/base-id-changed" {
                assert!(remediation.contains("base_id: "), "{remediation}");
                assert!(remediation.contains(SIDECAR), "{remediation}");
            }
            assert_eq!(vault.file(SIDECAR)?, held, "{tool} {arguments}");
        }
        drop(holder);
    }
    Ok(())
}

/// A write that leaves the id as it is goes on, warning only that the notes could not be looked after.
#[tokio::test]
async fn a_write_that_keeps_the_id_is_made_while_the_database_is_lost() -> Result<(), BoxError> {
    let vault = noted().await?;
    let server = server(&vault)?;
    let server = vault.lose_under(server, support::record_notes::server)?;

    let kept = json!({"path": SIDECAR, "patch": {"last_update": "t1"}});
    let result = call(&server, "frontmatter_update", kept).await?;

    assert_eq!(result.is_error, Some(false), "{result:?}");
    Ok(())
}

#[tokio::test]
async fn the_id_of_records_in_a_sound_database_cannot_be_written_away_either() -> Result<(), BoxError> {
    let vault = noted().await?;
    let id = vault.base_id(SIDECAR)?;
    let server = server(&vault)?;

    let write = replacing(&server, without_id(&vault)?).await?;
    let (code, _) = refusal(&server, "fs_write_file", write).await?;

    assert_eq!(code, "records/base-id-changed");
    assert_eq!(vault.base_id(SIDECAR)?, id);
    ok(&server, "base_record_create", book("next")).await?;
    Ok(())
}

/// By hand, outside the tools, is how the records are given up.
#[tokio::test]
async fn an_id_removed_by_hand_once_the_database_is_gone_leaves_a_base_of_notes_to_be_taken_in() -> Result<(), BoxError>
{
    let vault = noted().await?;
    std::fs::remove_file(vault.database())?;
    strip(&vault, SIDECAR, "base_id")?;
    let server = server(&vault)?;

    let created = ok(&server, "base_record_create", book("next")).await?;

    assert_eq!(created["key"], json!("BOOK-003"));
    Ok(())
}

/// A commit waiting its turn keeps the database open after the server has gone, and Windows removes no file that is.
#[cfg(unix)]
#[tokio::test]
async fn restoring_an_earlier_sidecar_over_a_lost_database_is_refused() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let mut config = vault.configured()?;
    config.vaults[0].git.enabled = true;
    let server = ContextOsServer::try_from(config)?;
    ok(&server, "git_init", json!({})).await?;
    server.flush_git()?;
    let repository = git2::Repository::open(vault.vault.path())?;
    let before_the_database = repository.head()?.peel_to_commit()?.id().to_string();
    ok(&server, "base_record_create", book("next")).await?;
    server.flush_git()?;
    std::fs::remove_file(vault.database())?;
    let held = vault.file(SIDECAR)?;

    let request = json!({"path": SIDECAR, "ref": before_the_database});
    let (code, _) = refusal(&server, "git_restore", request).await?;

    assert_eq!(code, "records/base-id-changed");
    assert_eq!(vault.file(SIDECAR)?, held);
    Ok(())
}

const OTHER_SIDECAR: &str = "memory/games.md";
const UNKNOWN_ID: &str = "0123456789abcdef0123456789abcdef";

/// Beside the reading base, which holds records, a second base of records that is registered and holds none.
async fn with_an_empty_base() -> Result<(RecordVault, ContextOsServer), BoxError> {
    let vault = noted().await?;
    vault.put("memory/games.base", "filters: file.inFolder(\"memory/games\")\n")?;
    vault.put(
        OTHER_SIDECAR,
        &sidecar(0, SQLITE).replace("reading.base|reading", "games.base|games"),
    )?;
    let server = server(&vault)?;
    let mut game = book("next");
    game["path"] = json!("memory/games.base");
    let created = ok(&server, "base_record_create", game).await?;
    ok(&server, "fs_delete_file", json!({"path": created["path"]})).await?;
    Ok((vault, server))
}

/// Has the sidecar at `path` hold `to` where it held `from`, as anything outside the server would.
fn rename_id(vault: &RecordVault, path: &str, from: &str, to: &str) -> Result<(), BoxError> {
    let held = vault.file(path)?;
    assert!(held.contains(from), "{held}");
    vault.put(path, &held.replace(from, to))
}

async fn id_refusal(server: &ContextOsServer, path: &str, id: Value) -> Result<String, BoxError> {
    let request = json!({"path": path, "patch": {"base_id": id}});
    Ok(refusal(server, "frontmatter_update", request).await?.0)
}

/// The row still says the database holds the records, whatever the sidecar has since stopped saying.
#[tokio::test]
async fn the_id_is_kept_by_a_sidecar_that_no_longer_says_its_records_are_in_the_database() -> Result<(), BoxError> {
    let vault = noted().await?;
    let id = vault.base_id(SIDECAR)?;
    strip(&vault, SIDECAR, "primary")?;
    let server = server(&vault)?;

    let code = id_refusal(&server, SIDECAR, Value::Null).await?;

    assert_eq!(code, "records/base-id-changed");
    assert_eq!(vault.base_id(SIDECAR)?, id);
    Ok(())
}

#[tokio::test]
async fn the_id_is_kept_by_a_sidecar_left_without_its_base_file() -> Result<(), BoxError> {
    let vault = noted().await?;
    let id = vault.base_id(SIDECAR)?;
    std::fs::remove_file(vault.path("memory/reading.base"))?;
    let server = server(&vault)?;

    let code = id_refusal(&server, SIDECAR, Value::Null).await?;

    assert_eq!(code, "records/base-id-changed");
    assert_eq!(vault.base_id(SIDECAR)?, id);
    Ok(())
}

#[tokio::test]
async fn a_sidecar_naming_no_base_is_given_only_the_id_recorded_at_its_own_path() -> Result<(), BoxError> {
    let (vault, server) = with_an_empty_base().await?;
    let own = vault.base_id(SIDECAR)?;
    let anothers = vault.base_id(OTHER_SIDECAR)?;
    rename_id(&vault, SIDECAR, &own, UNKNOWN_ID)?;

    let code = id_refusal(&server, SIDECAR, json!(anothers)).await?;

    assert_eq!(code, "records/base-id-changed");
    assert_eq!(vault.base_id(SIDECAR)?, UNKNOWN_ID);
    ok(
        &server,
        "frontmatter_update",
        json!({"path": SIDECAR, "patch": {"base_id": own}}),
    )
    .await?;
    Ok(())
}

/// A base renamed onto a path where an empty row is recorded keeps its own id: taking that row's would leave its
/// records behind.
#[tokio::test]
async fn a_renamed_base_does_not_trade_its_id_for_that_of_an_empty_row_at_its_new_path() -> Result<(), BoxError> {
    let (vault, server) = with_an_empty_base().await?;
    let own = vault.base_id(SIDECAR)?;
    let empty = vault.base_id(OTHER_SIDECAR)?;
    std::fs::remove_file(vault.path("memory/games.base"))?;
    std::fs::remove_file(vault.path(OTHER_SIDECAR))?;
    vault.rename("memory/reading.base", "memory/games.base")?;
    vault.rename(SIDECAR, OTHER_SIDECAR)?;

    let code = id_refusal(&server, OTHER_SIDECAR, json!(empty)).await?;

    assert_eq!(code, "records/base-id-changed");
    assert_eq!(vault.base_id(OTHER_SIDECAR)?, own);
    Ok(())
}

#[tokio::test]
async fn a_sidecar_holding_the_id_of_a_base_still_in_place_can_be_given_its_own_back() -> Result<(), BoxError> {
    let (vault, server) = with_an_empty_base().await?;
    let readings = vault.base_id(SIDECAR)?;
    let own = vault.base_id(OTHER_SIDECAR)?;
    rename_id(&vault, OTHER_SIDECAR, &own, &readings)?;

    ok(
        &server,
        "frontmatter_update",
        json!({"path": OTHER_SIDECAR, "patch": {"base_id": own}}),
    )
    .await?;

    assert_eq!(vault.base_id(OTHER_SIDECAR)?, own);
    Ok(())
}
