//! A refusal that names which id is a base's own says exactly what to write in the sidecar, and writing that
//! with a tool has the base served again. No other write of a `base_id` is accepted.

mod support;

use contextos_mcp::ContextOsServer;
use serde_json::{Value, json};
use support::record_lost::{FIRST, books, text};
use support::record_marked::strip;
use support::record_notes::{WITHOUT_NOTES, read, redeclare, server};
use support::record_vault::{BoxError, RecordVault, SQLITE, book, call, ok, refused, sidecar};

const BASE: &str = "memory/reading.base";
const SIDECAR: &str = "memory/reading.md";
const OTHER: &str = "0123456789abcdef0123456789abcdef";

/// The code and remediation of a call that must be refused.
async fn refusal(server: &ContextOsServer, name: &'static str, arguments: Value) -> Result<(String, String), BoxError> {
    let result = call(server, name, arguments).await?;
    let body = result.structured_content.unwrap_or(Value::Null);
    assert_eq!(result.is_error, Some(true), "{name}: {body}");
    Ok((text(&body, "code").to_owned(), text(&body, "remediation").to_owned()))
}

/// Follows the remedy of a base refused with `code`, which must say the id to write and where.
async fn apply(vault: &RecordVault, sidecar: &str, id: &str, code: &str) -> Result<ContextOsServer, BoxError> {
    let server = server(vault)?;
    let (found, remediation) = refusal(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
    assert_eq!(found, code, "{remediation}");
    for part in [sidecar, &format!("base_id: {id}")] {
        assert!(remediation.contains(part), "{part}: {remediation}");
    }
    let patch = json!({"base_id": id, "primary": "sqlite"});
    ok(&server, "frontmatter_update", json!({"path": sidecar, "patch": patch})).await?;
    Ok(server)
}

async fn assert_served(server: &ContextOsServer, base: &str) -> Result<(), BoxError> {
    assert!(read(server, FIRST).await?.contains("BOOK-001"));
    let mut request = book("next");
    request["path"] = json!(base);
    let created = ok(server, "base_record_create", request).await?;
    assert_eq!(created["key"], json!("BOOK-003"));
    Ok(())
}

/// A second base of records, over its own folder, with one record.
async fn games(vault: &RecordVault) -> Result<String, BoxError> {
    vault.put("memory/games.base", "filters: file.inFolder(\"memory/games\")\n")?;
    let declared = sidecar(0, SQLITE).replace("reading.base|reading", "games.base|games");
    vault.put("memory/games.md", &declared)?;
    let mut request = book("next");
    request["path"] = json!("memory/games.base");
    ok(&server(vault)?, "base_record_create", request).await?;
    vault.base_id("memory/games.md")
}

#[tokio::test]
async fn an_id_that_has_no_row_is_put_right_by_a_tool() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let id = vault.base_id(SIDECAR)?;
    redeclare(&vault, &id, OTHER)?;

    let server = apply(&vault, SIDECAR, &id, "records/base-missing").await?;

    assert_served(&server, BASE).await
}

#[tokio::test]
async fn the_id_of_another_base_is_put_right_by_a_tool() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let id = vault.base_id(SIDECAR)?;
    let other = games(&vault).await?;
    redeclare(&vault, &id, &other)?;

    let server = apply(&vault, SIDECAR, &id, "records/base-copied").await?;

    assert_served(&server, BASE).await?;
    ok(
        &server,
        "fs_read_text_file",
        json!({"path": "memory/games/book-001.md"}),
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_base_renamed_by_hand_that_lost_its_id_is_given_it_back_by_a_tool() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let id = vault.base_id(SIDECAR)?;
    vault.rename(BASE, "memory/books.base")?;
    vault.rename(SIDECAR, "memory/books.md")?;
    strip(&vault, "memory/books.md", "base_id")?;

    let server = apply(&vault, "memory/books.md", &id, "records/base-unnamed").await?;

    assert_served(&server, "memory/books.base").await
}

#[tokio::test]
async fn a_base_cannot_be_given_an_id_in_place_of_the_one_that_is_its_own() -> Result<(), BoxError> {
    for (renamed, emptied) in [(false, false), (true, false), (true, true)] {
        let vault = books(WITHOUT_NOTES).await?;
        if emptied {
            let server = server(&vault)?;
            for record in [FIRST, "memory/reading/book-002.md"] {
                ok(&server, "fs_delete_file", json!({"path": record, "hard": true})).await?;
            }
        }
        let other = games(&vault).await?;
        let id = vault.base_id(SIDECAR)?;
        let sidecar = if renamed {
            vault.rename(BASE, "memory/books.base")?;
            vault.rename(SIDECAR, "memory/books.md")?;
            "memory/books.md"
        } else {
            SIDECAR
        };
        let held = vault.file(sidecar)?;
        let server = server(&vault)?;

        // Another base's id, and one that is not registered.
        for wrong in [other.as_str(), OTHER] {
            let request = json!({"path": sidecar, "patch": {"base_id": wrong}});
            assert_eq!(
                refused(&server, "frontmatter_update", request).await?,
                "records/base-id-changed",
                "{renamed} {emptied} {wrong}"
            );
            assert_eq!(vault.file(sidecar)?, held);
        }
        assert_eq!(vault.base_id(sidecar)?, id);
    }
    Ok(())
}

#[tokio::test]
async fn the_refusal_of_a_parting_write_names_the_id_to_leave() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let id = vault.base_id(SIDECAR)?;
    let server = server(&vault)?;

    let request = json!({"path": SIDECAR, "patch": {"base_id": OTHER}});
    let (code, remediation) = refusal(&server, "frontmatter_update", request).await?;

    assert_eq!(code, "records/base-id-changed");
    assert!(remediation.contains(&format!("base_id: {id}")), "{remediation}");
    Ok(())
}

/// The repair is only a repair while the sidecar goes on saying that the database holds the records.
#[tokio::test]
async fn the_right_id_is_not_taken_by_a_sidecar_that_stops_declaring_sqlite() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let id = vault.base_id(SIDECAR)?;
    redeclare(&vault, &id, OTHER)?;
    let server = server(&vault)?;
    let before = vault.file(SIDECAR)?;

    let patch = json!({"base_id": id, "primary": null, "secondary": null});
    let (code, _) = refusal(&server, "frontmatter_update", json!({"path": SIDECAR, "patch": patch})).await?;

    assert_eq!(code, "records/base-id-changed");
    assert_eq!(vault.file(SIDECAR)?, before);
    Ok(())
}
