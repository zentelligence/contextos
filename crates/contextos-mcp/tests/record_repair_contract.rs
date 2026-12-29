//! A refusal that names which database is a base's own says exactly what to write in the sidecar, and writing that
//! with a tool has the base served again. No other write of a `database_id` is accepted.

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

/// Follows the remedy of a base refused as unnamed, which must say each part of what is then written.
async fn apply(vault: &RecordVault, sidecar: &str, id: &str) -> Result<ContextOsServer, BoxError> {
    let server = server(vault)?;
    let (code, remediation) = refusal(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
    assert_eq!(code, "records/database-unnamed", "{remediation}");
    for part in [
        sidecar,
        &format!("database_id: {id}"),
        "primary: sqlite",
        "template",
        "remove database_role",
    ] {
        assert!(remediation.contains(part), "{part}: {remediation}");
    }
    let patch = json!({"database_id": id, "primary": "sqlite", "database_role": null});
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
    vault.database_id("memory/games.md")
}

#[tokio::test]
async fn an_id_that_has_no_database_is_put_right_by_a_tool() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let id = vault.database_id(SIDECAR)?;
    redeclare(&vault, &id, OTHER)?;

    let server = apply(&vault, SIDECAR, &id).await?;

    assert_served(&server, BASE).await
}

#[tokio::test]
async fn the_id_of_another_bases_database_is_put_right_by_a_tool() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let id = vault.database_id(SIDECAR)?;
    let other = games(&vault).await?;
    redeclare(&vault, &id, &other)?;

    let server = apply(&vault, SIDECAR, &id).await?;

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
    let id = vault.database_id(SIDECAR)?;
    vault.rename(BASE, "memory/books.base")?;
    vault.rename(SIDECAR, "memory/books.md")?;
    strip(&vault, "memory/books.md", "database_id")?;

    let server = apply(&vault, "memory/books.md", &id).await?;

    assert_served(&server, "memory/books.base").await
}

#[tokio::test]
async fn a_primary_marked_as_a_copy_is_unmarked_by_a_tool() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let id = vault.database_id(SIDECAR)?;
    redeclare(&vault, "database_id:", "database_role: secondary\ndatabase_id:")?;

    let server = apply(&vault, SIDECAR, &id).await?;

    assert_served(&server, BASE).await
}

#[tokio::test]
async fn a_base_cannot_be_given_a_database_in_place_of_the_one_that_may_be_its_own() -> Result<(), BoxError> {
    for (renamed, emptied) in [(false, false), (true, false), (true, true)] {
        let vault = books(WITHOUT_NOTES).await?;
        if emptied {
            let server = server(&vault)?;
            for record in [FIRST, "memory/reading/book-002.md"] {
                ok(&server, "fs_delete_file", json!({"path": record, "hard": true})).await?;
            }
        }
        let other = games(&vault).await?;
        let id = vault.database_id(SIDECAR)?;
        let sidecar = if renamed {
            vault.rename(BASE, "memory/books.base")?;
            vault.rename(SIDECAR, "memory/books.md")?;
            "memory/books.md"
        } else {
            SIDECAR
        };
        let held = vault.file(sidecar)?;
        let server = server(&vault)?;

        // Another base's database, and one that is not there.
        for wrong in [other.as_str(), OTHER] {
            let request = json!({"path": sidecar, "patch": {"database_id": wrong}});
            assert_eq!(
                refused(&server, "frontmatter_update", request).await?,
                "records/database-primary",
                "{renamed} {emptied} {wrong}"
            );
            assert_eq!(vault.file(sidecar)?, held);
        }
        assert_eq!(vault.database_id(sidecar)?, id);
    }
    Ok(())
}

#[tokio::test]
async fn the_refusal_of_a_parting_write_names_the_id_to_leave() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let id = vault.database_id(SIDECAR)?;
    let server = server(&vault)?;

    let request = json!({"path": SIDECAR, "patch": {"database_id": OTHER}});
    let (code, remediation) = refusal(&server, "frontmatter_update", request).await?;

    assert_eq!(code, "records/database-primary");
    assert!(remediation.contains(&format!("database_id: {id}")), "{remediation}");
    assert!(remediation.contains("database_role"), "{remediation}");
    Ok(())
}

#[tokio::test]
async fn the_refusal_of_an_unguarded_write_names_the_database() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let id = vault.database_id(SIDECAR)?;
    std::fs::remove_file(vault.state.path().join(format!("records/{id}.sqlite")))?;
    let server = server(&vault)?;

    let request = json!({"path": SIDECAR, "patch": {"database_id": null}});
    let (code, remediation) = refusal(&server, "frontmatter_update", request).await?;

    assert_eq!(code, "records/database-missing");
    for part in [
        format!("records/{id}.sqlite"),
        format!("records/{id}.primary"),
        "database_id".to_owned(),
        SIDECAR.to_owned(),
    ] {
        assert!(remediation.contains(&part), "{part}: {remediation}");
    }
    Ok(())
}

/// The repair is only a repair while the sidecar goes on saying that the database holds the records.
#[tokio::test]
async fn the_right_id_is_not_taken_by_a_sidecar_that_stops_declaring_sqlite() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let id = vault.database_id(SIDECAR)?;
    redeclare(&vault, &id, OTHER)?;
    let server = server(&vault)?;
    let before = vault.file(SIDECAR)?;

    let patch = json!({"database_id": id, "primary": null, "secondary": null});
    let (code, _) = refusal(&server, "frontmatter_update", json!({"path": SIDECAR, "patch": patch})).await?;

    assert_eq!(code, "records/database-missing");
    assert_eq!(vault.file(SIDECAR)?, before);
    Ok(())
}
