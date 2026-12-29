//! A generated note that was edited directly: its text goes to the platform trash before the note is brought back
//! into line with its record, and the result says so.
//!
//! The trash is the platform's, found from the environment, so each case runs in a child process whose home and
//! temporary folders lie in a directory of its own.
#![cfg(target_os = "linux")]

mod support;

use std::path::Path;

use serde_json::json;
use support::record_notes::{FIRST, NOTES, SECOND, paged, read, redeclare, server, warned};
use support::record_vault::{BoxError, RecordVault, book, ok};

const SANDBOX: &str = "CONTEXTOS_NOTE_TRASH_SANDBOX";
const EDITED: &str = "---\nid: BOOK-001\n---\nTyped straight into the note.\n";

/// Runs the named test of this file with its trash and temporary folders inside `home`.
fn sandboxed(child: &str, home: &Path) -> Result<(), BoxError> {
    let output = std::process::Command::new(std::env::current_exe()?)
        .args(["--exact", child, "--nocapture"])
        .env(SANDBOX, "1")
        .env("XDG_DATA_HOME", home)
        .env("HOME", home)
        .env("TMPDIR", home)
        .output()?;
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && report.contains("1 passed"),
        "{report}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// The texts in the sandbox's trash.
fn trashed(home: &Path) -> Result<Vec<String>, BoxError> {
    let folder = home.join("Trash/files");
    if !folder.is_dir() {
        return Ok(Vec::new());
    }
    std::fs::read_dir(folder)?
        .map(|entry| Ok(std::fs::read_to_string(entry?.path())?))
        .collect()
}

/// A vault with one record whose note has since been edited by hand.
async fn edited() -> Result<(RecordVault, contextos_mcp::ContextOsServer), BoxError> {
    let vault = RecordVault::declared(NOTES)?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", book("next")).await?;
    vault.put(FIRST, EDITED)?;
    Ok((vault, server))
}

#[test]
fn an_update_keeps_the_edited_text_in_the_trash_and_overwrites_the_note() -> Result<(), BoxError> {
    let home = tempfile::tempdir()?;
    sandboxed("update_child", home.path())?;
    assert_eq!(trashed(home.path())?, [EDITED]);
    Ok(())
}

#[tokio::test]
async fn update_child() -> Result<(), BoxError> {
    if std::env::var_os(SANDBOX).is_none() {
        return Ok(());
    }
    let (vault, server) = edited().await?;

    let codes = warned(&server, "frontmatter_update", paged(FIRST, 6), FIRST).await?;

    assert_eq!(codes, ["records/note-edited"]);
    assert_eq!(vault.file(FIRST)?, read(&server, FIRST).await?);
    assert!(!vault.file(FIRST)?.contains("Typed straight"));
    Ok(())
}

#[test]
fn a_move_keeps_the_edited_text_in_the_trash() -> Result<(), BoxError> {
    let home = tempfile::tempdir()?;
    sandboxed("move_child", home.path())?;
    assert_eq!(trashed(home.path())?, [EDITED]);
    Ok(())
}

#[tokio::test]
async fn move_child() -> Result<(), BoxError> {
    if std::env::var_os(SANDBOX).is_none() {
        return Ok(());
    }
    let (vault, server) = edited().await?;
    let moved = "memory/reading/shelf/book-001.md";

    let codes = warned(
        &server,
        "fs_move_file",
        json!({"source": FIRST, "destination": moved}),
        moved,
    )
    .await?;

    assert_eq!(codes, ["records/note-edited"]);
    assert!(!vault.path(FIRST).exists());
    assert_eq!(vault.file(moved)?, read(&server, moved).await?);
    Ok(())
}

#[test]
fn a_hard_delete_still_keeps_the_edited_text_in_the_trash() -> Result<(), BoxError> {
    let home = tempfile::tempdir()?;
    sandboxed("delete_child", home.path())?;
    assert_eq!(trashed(home.path())?, [EDITED]);
    Ok(())
}

#[tokio::test]
async fn delete_child() -> Result<(), BoxError> {
    if std::env::var_os(SANDBOX).is_none() {
        return Ok(());
    }
    let (vault, server) = edited().await?;

    let codes = warned(&server, "fs_delete_file", json!({"path": FIRST, "hard": true}), FIRST).await?;

    assert_eq!(codes, ["records/note-edited"]);
    assert!(!vault.path(FIRST).exists());
    Ok(())
}

#[test]
fn a_recoverable_delete_trashes_the_record_and_the_edited_text() -> Result<(), BoxError> {
    let home = tempfile::tempdir()?;
    sandboxed("trash_delete_child", home.path())?;
    let texts = trashed(home.path())?;
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert!(texts.iter().any(|text| text == EDITED), "{texts:?}");
    Ok(())
}

#[tokio::test]
async fn trash_delete_child() -> Result<(), BoxError> {
    if std::env::var_os(SANDBOX).is_none() {
        return Ok(());
    }
    let (vault, server) = edited().await?;

    let codes = warned(&server, "fs_delete_file", json!({"path": FIRST}), FIRST).await?;

    assert_eq!(codes, ["records/note-edited"]);
    assert!(!vault.path(FIRST).exists());
    Ok(())
}

#[test]
fn an_edited_note_is_left_alone_when_its_text_cannot_be_trashed() -> Result<(), BoxError> {
    let home = tempfile::tempdir()?;
    // A file where the trash folder must go stops anything being trashed.
    std::fs::write(home.path().join("Trash"), "in the way")?;
    sandboxed("untrashable_child", home.path())
}

#[tokio::test]
async fn untrashable_child() -> Result<(), BoxError> {
    if std::env::var_os(SANDBOX).is_none() {
        return Ok(());
    }
    let (vault, server) = edited().await?;

    let codes = warned(&server, "frontmatter_update", paged(FIRST, 6), FIRST).await?;
    assert_eq!(codes, ["records/note-kept"]);
    assert_eq!(vault.file(FIRST)?, EDITED);
    assert!(read(&server, FIRST).await?.contains("pages: 6"));

    let codes = warned(&server, "fs_delete_file", json!({"path": FIRST, "hard": true}), FIRST).await?;
    assert_eq!(codes, ["records/note-kept"]);
    assert_eq!(vault.file(FIRST)?, EDITED);
    Ok(())
}

#[test]
fn a_note_overwritten_as_a_server_starts_is_reported_by_the_next_write() -> Result<(), BoxError> {
    let home = tempfile::tempdir()?;
    sandboxed("start_child", home.path())?;
    assert_eq!(trashed(home.path())?, [EDITED]);
    Ok(())
}

#[tokio::test]
async fn start_child() -> Result<(), BoxError> {
    if std::env::var_os(SANDBOX).is_none() {
        return Ok(());
    }
    let (vault, first) = edited().await?;
    // The record moves on while no note is kept, so that the next start has the note to write.
    redeclare(&vault, "secondary: notes", "secondary: none")?;
    ok(&first, "frontmatter_update", paged(FIRST, 8)).await?;
    redeclare(&vault, "secondary: none", "secondary: notes")?;

    let second = server(&vault)?;
    assert_eq!(vault.file(FIRST)?, read(&second, FIRST).await?);
    let codes = warned(&second, "base_record_create", book("next"), FIRST).await?;

    assert_eq!(codes, ["records/note-edited"]);
    assert_eq!(vault.file(SECOND)?, read(&second, SECOND).await?);
    ok(&second, "frontmatter_update", paged(SECOND, 1)).await?;
    Ok(())
}

#[test]
fn a_note_left_behind_is_still_kept_safe_when_its_record_is_deleted() -> Result<(), BoxError> {
    let home = tempfile::tempdir()?;
    sandboxed("left_behind_child", home.path())?;
    assert_eq!(trashed(home.path())?, [EDITED]);
    Ok(())
}

#[tokio::test]
async fn left_behind_child() -> Result<(), BoxError> {
    if std::env::var_os(SANDBOX).is_none() {
        return Ok(());
    }
    let (vault, server) = edited().await?;
    redeclare(&vault, "secondary: notes", "secondary: none")?;
    ok(&server, "frontmatter_update", paged(FIRST, 8)).await?;
    assert_eq!(vault.file(FIRST)?, EDITED, "no longer updated");

    let codes = warned(&server, "fs_delete_file", json!({"path": FIRST, "hard": true}), FIRST).await?;

    assert_eq!(codes, ["records/note-edited"]);
    assert!(!vault.path(FIRST).exists());
    Ok(())
}

#[test]
fn a_restore_goes_on_past_an_edited_note_and_keeps_its_text_in_the_trash() -> Result<(), BoxError> {
    let home = tempfile::tempdir()?;
    sandboxed("restore_child", home.path())?;
    assert_eq!(trashed(home.path())?, [EDITED]);
    Ok(())
}

#[tokio::test]
async fn restore_child() -> Result<(), BoxError> {
    if std::env::var_os(SANDBOX).is_none() {
        return Ok(());
    }
    let vault = RecordVault::declared(NOTES)?;
    let mut config = RecordVault::config(vault.vault.path(), vault.state.path())?;
    config.vaults[0].git.enabled = true;
    let server = contextos_mcp::ContextOsServer::try_from(config)?;
    ok(&server, "git_init", json!({})).await?;
    for _ in 0..2 {
        ok(&server, "base_record_create", book("next")).await?;
    }
    server.flush_git()?;
    let baseline = git2::Repository::open(vault.vault.path())?
        .head()?
        .peel_to_commit()?
        .id()
        .to_string();
    for path in [FIRST, SECOND] {
        ok(&server, "frontmatter_update", paged(path, 6)).await?;
    }
    vault.put(FIRST, EDITED)?;

    let request = json!({"path": "memory/reading", "ref": baseline});
    let codes = warned(&server, "git_restore", request, FIRST).await?;

    assert_eq!(codes, ["records/note-edited"]);
    for path in [FIRST, SECOND] {
        let record = read(&server, path).await?;
        assert!(!record.contains("pages: 6"), "{path}: {record}");
        assert_eq!(vault.file(path)?, record, "{path}");
    }
    Ok(())
}
