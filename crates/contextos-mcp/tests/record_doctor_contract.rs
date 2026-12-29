//! What `doctor` says of record databases. Looking changes nothing, in the vault or in its state.

mod support;

use contextos_mcp::ContextOsServer;
use serde_json::{Value, json};
use support::record_copy::{COPIED, holding, written};
use support::record_lost::{
    BASE, FIRST, SECOND, books, damage, database_path, files, finding, findings, lose, noted, rebuild, record_state,
    resolve, text,
};
use support::record_notes::{WITHOUT_NOTES, server};
use support::record_vault::{BoxError, READING_BASE, RecordVault, SQLITE};

/// The finding of `kind`, after asserting that reporting it left the vault and its state as they were.
async fn looked(vault: &RecordVault, server: &ContextOsServer, kind: &str) -> Result<Value, BoxError> {
    let before = (files(vault.vault.path())?, record_state(vault)?);
    let found = finding(server, kind).await?;
    assert_eq!(files(vault.vault.path())?, before.0, "the vault changed");
    assert_eq!(record_state(vault)?, before.1, "the state changed");
    Ok(found)
}

/// Asserts a failure that names the base and its code and that `doctor_resolve` is not to take up on its own.
fn assert_fails(found: &Value, code: &str) {
    assert_eq!(text(found, "status"), "fail", "{found}");
    assert!(text(found, "message").contains(BASE), "{found}");
    assert!(text(found, "message").contains(code), "{found}");
    assert!(!text(found, "action").is_empty(), "{found}");
    assert_eq!(found["auto_fixable"], json!(false), "{found}");
    assert!(found.get("remediation").is_none(), "{found}");
}

fn offers_rebuild(found: &Value) -> bool {
    text(found, "action").contains("doctor_resolve") && text(found, "action").contains(&format!("://{BASE}"))
}

#[tokio::test]
async fn a_vault_with_no_record_database_has_no_record_check() -> Result<(), BoxError> {
    let vault = RecordVault::empty()?;
    vault.put("memory/reading.base", READING_BASE)?;

    assert_eq!(findings(&server(&vault)?).await?, Vec::<Value>::new());
    Ok(())
}

#[tokio::test]
async fn healthy_record_databases_pass_as_one_check() -> Result<(), BoxError> {
    let vault = noted().await?;

    let found = looked(&vault, &server(&vault)?, "record_databases").await?;

    assert_eq!(text(&found, "status"), "pass", "{found}");
    assert_eq!(findings(&server(&vault)?).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_missing_database_is_reported_with_what_a_rebuild_would_use_and_lose() -> Result<(), BoxError> {
    let vault = noted().await?;
    let server = server(&vault)?;
    lose(&vault)?;

    let found = looked(&vault, &server, "record_database_missing").await?;

    assert_fails(&found, "records/database-missing");
    let message = text(&found, "message");
    for part in ["2 notes", "all fit", "lost", "used again"] {
        assert!(message.contains(part), "{part}: {message}");
    }
    assert!(!message.contains("Body"), "{message}");
    assert!(offers_rebuild(&found), "{found}");
    assert!(text(&found, "action").contains("moved or renamed"), "{found}");
    // The path the action gives is one the tool takes.
    let named = text(&found, "action")
        .split('"')
        .nth(1)
        .ok_or("the action quotes no path")?;
    let outcomes = resolve(&server, json!({"path": named, "dry_run": true})).await?;
    assert!(text(&outcomes[0], "message").contains("would rebuild"), "{outcomes:?}");
    Ok(())
}

#[tokio::test]
async fn a_base_that_writes_no_notes_is_warned_that_its_notes_may_be_old() -> Result<(), BoxError> {
    let vault = noted().await?;
    let sidecar = vault.file("memory/reading.md")?;
    vault.put(
        "memory/reading.md",
        &sidecar.replace("secondary: notes", "secondary: none"),
    )?;
    lose(&vault)?;

    let found = finding(&server(&vault)?, "record_database_missing").await?;

    assert!(text(&found, "message").contains("secondary: none"), "{found}");
    Ok(())
}

#[tokio::test]
async fn a_damaged_database_is_reported() -> Result<(), BoxError> {
    let vault = noted().await?;
    let server = server(&vault)?;
    damage(&vault)?;

    let found = looked(&vault, &server, "record_database_damaged").await?;

    assert_fails(&found, "records/database-damaged");
    assert!(offers_rebuild(&found), "{found}");
    Ok(())
}

#[tokio::test]
async fn a_database_cut_short_is_damaged() -> Result<(), BoxError> {
    let vault = noted().await?;
    let file = database_path(&vault)?;
    let bytes = std::fs::read(&file)?;
    std::fs::write(&file, &bytes[..bytes.len() / 2])?;

    let found = looked(&vault, &server(&vault)?, "record_database_damaged").await?;

    assert_fails(&found, "records/database-damaged");
    Ok(())
}

#[tokio::test]
async fn notes_that_would_stop_a_rebuild_are_named_and_no_rebuild_is_offered() -> Result<(), BoxError> {
    let vault = noted().await?;
    lose(&vault)?;
    vault.put(
        "memory/reading/loose.md",
        "---\nid: loose\nstate: a\nsecret: hunter2\n---\nPrivate body.\n",
    )?;

    let found = looked(&vault, &server(&vault)?, "record_database_missing").await?;

    let message = text(&found, "message");
    assert!(message.contains("memory/reading/loose.md"), "{message}");
    assert!(
        !message.contains("hunter2") && !message.contains("Private"),
        "{message}"
    );
    assert!(!offers_rebuild(&found), "{found}");
    Ok(())
}

#[tokio::test]
async fn a_lost_database_with_no_notes_has_only_restoring_it() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    lose(&vault)?;

    let found = looked(&vault, &server(&vault)?, "record_database_missing").await?;

    assert!(text(&found, "message").contains("no notes"), "{found}");
    assert!(!offers_rebuild(&found), "{found}");
    assert!(text(&found, "action").contains("Restore"), "{found}");
    Ok(())
}

#[tokio::test]
async fn a_locked_database_is_not_called_damaged() -> Result<(), BoxError> {
    let vault = noted().await?;
    let server = server(&vault)?;
    let holder = rusqlite::Connection::open(database_path(&vault)?)?;
    holder.execute_batch("BEGIN EXCLUSIVE")?;

    let found = finding(&server, "record_database_unreadable").await?;

    assert_eq!(text(&found, "status"), "pass", "{found}");
    assert!(text(&found, "message").contains("records/database-busy"), "{found}");
    holder.execute_batch("ROLLBACK")?;
    Ok(())
}

#[tokio::test]
async fn a_database_of_another_layout_or_an_empty_file_is_unreadable_and_not_offered_a_rebuild() -> Result<(), BoxError>
{
    let vault = noted().await?;
    rusqlite::Connection::open(database_path(&vault)?)?.pragma_update(None, "user_version", 99)?;
    let found = looked(&vault, &server(&vault)?, "record_database_unreadable").await?;
    assert_fails(&found, "records/database-incompatible");
    assert!(!offers_rebuild(&found), "{found}");

    std::fs::write(database_path(&vault)?, b"")?;
    let found = looked(&vault, &server(&vault)?, "record_database_unreadable").await?;
    assert_fails(&found, "records/database-incompatible");
    assert!(text(&found, "message").contains("empty"), "{found}");
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn a_database_without_read_permission_is_unreadable() -> Result<(), BoxError> {
    use std::os::unix::fs::PermissionsExt;
    let vault = noted().await?;
    let server = server(&vault)?;
    let file = database_path(&vault)?;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000))?;
    // A privileged user reads it regardless, and then there is nothing to report.
    if std::fs::File::open(&file).is_ok() {
        return Ok(());
    }

    let found = finding(&server, "record_database_unreadable").await;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;

    assert_fails(&found?, "records/storage");
    Ok(())
}

#[tokio::test]
async fn a_copy_of_a_base_is_reported() -> Result<(), BoxError> {
    let vault = noted().await?;
    vault.put(
        "copy/reading.base",
        &READING_BASE.replace("memory/reading", "copy/reading"),
    )?;
    vault.put("copy/reading.md", &vault.file("memory/reading.md")?)?;

    let found = looked(&vault, &server(&vault)?, "record_database_shared").await?;

    assert_eq!(text(&found, "status"), "fail", "{found}");
    assert!(text(&found, "message").contains("copy/reading.base"), "{found}");
    assert!(text(&found, "message").contains("records/database-shared"), "{found}");
    Ok(())
}

#[tokio::test]
async fn a_stranded_sidecar_is_reported() -> Result<(), BoxError> {
    let vault = noted().await?;
    vault.rename("memory/reading.base", "memory/books.base")?;

    let found = looked(&vault, &server(&vault)?, "record_sidecar_stranded").await?;

    assert_eq!(text(&found, "status"), "fail", "{found}");
    assert!(text(&found, "message").contains("memory/reading.md"), "{found}");
    assert!(text(&found, "message").contains("records/sidecar-stranded"), "{found}");
    Ok(())
}

#[tokio::test]
async fn a_base_whose_sidecar_no_longer_names_its_database_is_reported() -> Result<(), BoxError> {
    let vault = noted().await?;
    std::fs::remove_file(vault.path("memory/reading.md"))?;

    let found = looked(&vault, &server(&vault)?, "record_database_unnamed").await?;

    assert_fails(&found, "records/database-unnamed");
    Ok(())
}

#[tokio::test]
async fn two_databases_for_one_base_with_no_id_are_reported() -> Result<(), BoxError> {
    let vault = noted().await?;
    let sidecar = vault.file("memory/reading.md")?;
    let without_id: String = sidecar
        .lines()
        .filter(|line| !line.starts_with("database_id"))
        .flat_map(|line| [line, "\n"])
        .collect();
    vault.put("memory/reading.md", &without_id)?;
    let file = database_path_of(&vault)?;
    std::fs::copy(&file, file.with_file_name("00000000000000000000000000000000.sqlite"))?;

    let found = looked(&vault, &server(&vault)?, "record_database_ambiguous").await?;

    assert_fails(&found, "records/database-ambiguous");
    Ok(())
}

fn database_path_of(vault: &RecordVault) -> Result<std::path::PathBuf, BoxError> {
    Ok(vault.databases()?.into_iter().next().ok_or("no database")?)
}

#[tokio::test]
async fn a_base_not_yet_promoted_is_reported_with_the_notes_in_the_way() -> Result<(), BoxError> {
    let loose = "memory/reading/loose.md";
    let note = written("BOOK-001", "next");
    let vault = holding(SQLITE, 1, &[(FIRST, &note), (loose, "No frontmatter.\n")])?;

    let found = looked(&vault, &server(&vault)?, "record_import_incomplete").await?;

    assert_fails(&found, "records/import-incomplete");
    assert!(text(&found, "message").contains(loose), "{found}");
    Ok(())
}

#[tokio::test]
async fn a_database_no_base_names_is_reported() -> Result<(), BoxError> {
    let vault = noted().await?;
    for file in [BASE, "memory/reading.md", FIRST, SECOND] {
        std::fs::remove_file(vault.path(file))?;
    }

    let found = looked(&vault, &server(&vault)?, "record_database_unused").await?;

    assert_eq!(text(&found, "status"), "fail", "{found}");
    assert!(text(&found, "message").contains(BASE), "{found}");
    assert_eq!(found["auto_fixable"], json!(false), "{found}");
    Ok(())
}

#[tokio::test]
async fn the_copy_left_by_a_base_of_notes_is_only_noted() -> Result<(), BoxError> {
    let note = written("BOOK-001", "next");
    let vault = holding(COPIED, 1, &[(FIRST, &note)])?;
    drop(server(&vault)?);
    for file in [BASE, "memory/reading.md"] {
        std::fs::remove_file(vault.path(file))?;
    }

    let found = finding(&server(&vault)?, "record_database_unused").await?;

    assert_eq!(text(&found, "status"), "pass", "{found}");
    Ok(())
}

#[tokio::test]
async fn an_unmanaged_vault_has_its_record_databases_checked() -> Result<(), BoxError> {
    let vault = noted().await?;
    lose(&vault)?;
    let mut config = RecordVault::config(vault.vault.path(), vault.state.path())?;
    config.vaults[0].managed = false;
    let server = ContextOsServer::try_from(config)?;

    finding(&server, "record_database_missing").await?;
    assert_eq!(rebuild(&server, true).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_journal_still_to_be_played_back_is_reported_and_left_to_be_played() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let server = server(&vault)?;
    let mut journal = database_path(&vault)?.into_os_string();
    journal.push("-journal");
    std::fs::write(journal, [1_u8; 64])?;

    let found = looked(&vault, &server, "record_database_unreadable").await?;

    assert!(
        text(&found, "message").contains("records/database-interrupted"),
        "{found}"
    );
    Ok(())
}

#[tokio::test]
async fn a_dry_run_rebuild_leaves_a_journal_still_to_be_played_back() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let server = server(&vault)?;
    let mut journal = database_path(&vault)?.into_os_string();
    journal.push("-journal");
    std::fs::write(journal, [1_u8; 64])?;
    let before = record_state(&vault)?;

    let outcomes = rebuild(&server, true).await?;

    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    assert_eq!(record_state(&vault)?, before, "the state changed");
    Ok(())
}
