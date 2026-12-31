//! A base of records taken out of the vault. Its row and counters stay in the database, so a base made again at its path
//! continues its keys, and another base over the same folder is refused while there could be something to lose.

mod support;

use contextos_mcp::ContextOsServer;
use serde_json::{Value, json};
use support::record_lost::{FIRST, SECOND, books, text};
use support::record_notes::{NOTES, WITHOUT_NOTES, server};
use support::record_vault::{BoxError, RecordVault, SQLITE, book, note, ok, refused, sidecar};

const BASE: &str = "memory/reading.base";
const SIDECAR: &str = "memory/reading.md";
const FILMS: &str = "memory/films.base";
const BOTH: [&str; 2] = [WITHOUT_NOTES, NOTES];

async fn remove(server: &ContextOsServer, path: &str) -> Result<(), BoxError> {
    ok(server, "fs_delete_file", json!({"path": path, "hard": true})).await?;
    Ok(())
}

/// Puts another base of records over the folder the reading base used.
fn another_base(vault: &RecordVault) -> Result<(), BoxError> {
    vault.put(FILMS, "filters: file.inFolder(\"memory/reading\")\n")?;
    let declared = sidecar(0, SQLITE).replace("reading.base|reading", "films.base|films");
    vault.put("memory/films.md", &declared)
}

fn film() -> Value {
    let mut request = book("next");
    request["path"] = json!(FILMS);
    request
}

async fn assert_serves_another_base(vault: &RecordVault) -> Result<(), BoxError> {
    another_base(vault)?;
    let created = ok(&server(vault)?, "base_record_create", film()).await?;
    assert_eq!(created["key"], json!("BOOK-001"));
    Ok(())
}

/// The message and remediation of a refusal of a record for the other base, which must carry `code`.
async fn refusal_of_another_base(vault: &RecordVault, code: &str) -> Result<(String, String), BoxError> {
    let result = support::record_vault::call(&server(vault)?, "base_record_create", film()).await?;
    let body = result.structured_content.unwrap_or(Value::Null);
    assert_eq!(body["code"], json!(code), "{body}");
    Ok((text(&body, "message").to_owned(), text(&body, "remediation").to_owned()))
}

#[tokio::test]
async fn a_base_made_again_where_a_removed_one_was_continues_its_keys() -> Result<(), BoxError> {
    for declaration in BOTH {
        let vault = books(declaration).await?;
        let id = vault.base_id(SIDECAR)?;
        let definition = vault.file(BASE)?;
        let server = server(&vault)?;
        for path in [FIRST, SECOND, BASE, SIDECAR] {
            remove(&server, path).await?;
        }

        assert_eq!(vault.register()?[0].id, id, "the row stays: {declaration}");
        vault.put(BASE, &definition)?;
        vault.put(SIDECAR, &sidecar(0, declaration))?;
        let created = ok(&server, "base_record_create", book("next")).await?;

        assert_eq!(created["key"], json!("BOOK-003"), "{declaration}");
        assert_eq!(vault.base_id(SIDECAR)?, id);
        assert_eq!(vault.register()?.len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn another_base_over_the_folder_of_a_removed_one_is_told_the_id_to_take_up() -> Result<(), BoxError> {
    for by_tool in [false, true] {
        let vault = books(WITHOUT_NOTES).await?;
        let id = vault.base_id(SIDECAR)?;
        {
            let server = server(&vault)?;
            for path in [FIRST, SECOND] {
                remove(&server, path).await?;
            }
            if by_tool {
                remove(&server, BASE).await?;
                remove(&server, SIDECAR).await?;
            }
        }
        if !by_tool {
            std::fs::remove_file(vault.path(BASE))?;
            std::fs::remove_file(vault.path(SIDECAR))?;
        }
        another_base(&vault)?;

        // Its keys were counted, so it is not passed over as holding nothing.
        let (message, remediation) = refusal_of_another_base(&vault, "records/base-unnamed").await?;
        assert!(message.contains(BASE), "{message}");
        assert!(remediation.contains(&format!("base_id: {id}")), "{remediation}");

        let declared =
            sidecar(0, &format!("base_id: {id}\n{SQLITE}")).replace("reading.base|reading", "films.base|films");
        vault.put("memory/films.md", &declared)?;
        let created = ok(&server(&vault)?, "base_record_create", film()).await?;
        assert_eq!(created["key"], json!("BOOK-003"));
    }
    Ok(())
}

#[tokio::test]
async fn a_base_that_never_held_a_key_leaves_its_folder_to_another() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    {
        let server = server(&vault)?;
        // An id of no series counts no key.
        let write = json!({"path": "memory/reading/dune.md", "content": note("dune", "next")});
        ok(&server, "fs_write_file", write).await?;
        remove(&server, "memory/reading/dune.md").await?;
    }
    std::fs::remove_file(vault.path(BASE))?;
    std::fs::remove_file(vault.path(SIDECAR))?;

    assert_serves_another_base(&vault).await
}

#[tokio::test]
async fn an_emptied_base_renamed_by_hand_that_lost_its_id_still_keeps_its_keys() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    {
        let server = server(&vault)?;
        for path in [FIRST, SECOND] {
            remove(&server, path).await?;
        }
    }
    vault.rename(BASE, "memory/books.base")?;
    let held = vault.file(SIDECAR)?;
    let kept: String = held
        .lines()
        .filter(|line| !line.starts_with("base_id"))
        .flat_map(|line| [line, "\n"])
        .collect();
    vault.put("memory/books.md", &kept)?;
    std::fs::remove_file(vault.path(SIDECAR))?;

    let mut request = book("next");
    request["path"] = json!("memory/books.base");

    assert_eq!(
        refused(&server(&vault)?, "base_record_create", request).await?,
        "records/base-unnamed"
    );
    Ok(())
}
