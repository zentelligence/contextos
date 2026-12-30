//! A base whose filters come to name another folder: its records keep their vault paths, and a base of notes moving to
//! SQLite takes the folder its notes are now in.

mod support;

use contextos_records::BaseRole;
use serde_json::json;
use support::record_copy::{COPIED, held, holding, promote, role, stored, written};
use support::record_notes::{WITHOUT_NOTES, server};
use support::record_vault::{BoxError, READING_BASE, RecordVault, book, ok, refused};

const OLD: &str = "memory/reading/book-001.md";
const NEW: &str = "memory/shelf/book-002.md";

/// Names `folder` in the reading base's filters, as anything outside the server would.
fn refilter(vault: &RecordVault, folder: &str) -> Result<(), BoxError> {
    vault.put("memory/reading.base", &READING_BASE.replace("memory/reading", folder))
}

/// A copy of one note, and then a base that names another folder, with one note of its own.
fn moved_on() -> Result<RecordVault, BoxError> {
    let vault = holding(COPIED, 2, &[(OLD, &written("BOOK-001", "next"))])?;
    drop(server(&vault)?);
    assert_eq!(held(&vault)?, [OLD]);
    vault.put(NEW, &written("BOOK-002", "read"))?;
    refilter(&vault, "memory/shelf")?;
    Ok(vault)
}

#[tokio::test]
async fn a_copy_takes_the_folder_its_base_now_names_along_with_the_notes_in_it() -> Result<(), BoxError> {
    let vault = moved_on()?;

    drop(server(&vault)?);

    assert_eq!(held(&vault)?, [NEW]);
    assert_eq!(stored(&vault, NEW)?.record.path, NEW);
    Ok(())
}

#[tokio::test]
async fn a_base_is_promoted_in_the_folder_it_now_names() -> Result<(), BoxError> {
    let vault = moved_on()?;
    promote(&vault, "none")?;

    let server = server(&vault)?;
    let created = ok(&server, "base_record_create", book("next")).await?;

    assert_eq!(role(&vault)?, BaseRole::Primary);
    assert_eq!(held(&vault)?, [NEW, "memory/shelf/book-003.md"]);
    assert_eq!(created["key"], "BOOK-003");
    Ok(())
}

#[tokio::test]
async fn a_folder_that_holds_every_record_is_taken_and_every_path_stays() -> Result<(), BoxError> {
    // Away from `memory`, where the server keeps its own logs and events.
    let vault = holding(WITHOUT_NOTES, 1, &[])?;
    refilter(&vault, "shelves/reading")?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", book("next")).await?;

    refilter(&vault, "shelves")?;
    ok(&server, "base_record_create", book("next")).await?;

    let paths = ["shelves/book-003.md", "shelves/reading/book-002.md"];
    assert_eq!(held(&vault)?, paths);
    ok(&server, "fs_read_text_file", json!({"path": paths[1]})).await?;
    refilter(&vault, "shelves/elsewhere")?;
    assert_eq!(
        refused(&server, "base_record_create", book("next")).await?,
        "records/folder-changed"
    );
    assert_eq!(held(&vault)?, paths);
    Ok(())
}
