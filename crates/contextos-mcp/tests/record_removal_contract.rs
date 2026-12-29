//! A base of records taken out of the vault. Removed by a tool once its records are gone, it leaves its folder free for
//! another base. Removed by hand, what is left of it refuses a base over the same folder only while there could be
//! something to lose, and says which files those are.

mod support;

use contextos_mcp::ContextOsServer;
use serde_json::{Value, json};
use support::record_lost::{FIRST, SECOND, books, findings, text};
use support::record_notes::{NOTES, WITHOUT_NOTES, server};
use support::record_vault::{BoxError, RecordVault, SQLITE, book, note, ok, refused, sidecar};

const BASE: &str = "memory/reading.base";
const SIDECAR: &str = "memory/reading.md";
const FILMS: &str = "memory/films.base";
const BOTH: [&str; 2] = [WITHOUT_NOTES, NOTES];

fn database_of(vault: &RecordVault, id: &str) -> std::path::PathBuf {
    vault.state.path().join("records").join(format!("{id}.sqlite"))
}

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
async fn a_base_removed_by_tool_after_its_records_leaves_its_folder_to_another() -> Result<(), BoxError> {
    for declaration in BOTH {
        let vault = books(declaration).await?;
        let id = vault.database_id(SIDECAR)?;
        let server = server(&vault)?;
        for path in [FIRST, SECOND, BASE] {
            remove(&server, path).await?;
        }
        assert_eq!(vault.markers()?, [] as [(String, String); 0], "{declaration}");
        remove(&server, SIDECAR).await?;

        assert!(database_of(&vault, &id).is_file(), "no tool deletes a database");
        assert_serves_another_base(&vault).await?;
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn a_base_that_cannot_be_deleted_keeps_its_marker() -> Result<(), BoxError> {
    use std::os::unix::fs::PermissionsExt as _;

    let vault = books(WITHOUT_NOTES).await?;
    let server = server(&vault)?;
    for path in [FIRST, SECOND] {
        remove(&server, path).await?;
    }
    let markers = vault.markers()?;
    let folder = vault.path("memory");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555))?;

    let result = support::record_vault::call(&server, "fs_delete_file", json!({"path": BASE, "hard": true})).await;
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755))?;

    assert_eq!(result?.is_error, Some(true));
    assert!(vault.path(BASE).is_file());
    assert_eq!(vault.markers()?, markers);
    Ok(())
}

#[tokio::test]
async fn an_emptied_base_removed_by_hand_is_refused_for_by_the_names_of_its_files() -> Result<(), BoxError> {
    for lost in [false, true] {
        let vault = books(WITHOUT_NOTES).await?;
        let id = vault.database_id(SIDECAR)?;
        {
            let server = server(&vault)?;
            for path in [FIRST, SECOND] {
                remove(&server, path).await?;
            }
        }
        std::fs::remove_file(vault.path(BASE))?;
        std::fs::remove_file(vault.path(SIDECAR))?;
        if lost {
            std::fs::remove_file(database_of(&vault, &id))?;
        }
        another_base(&vault)?;
        let code = if lost {
            "records/database-missing"
        } else {
            "records/database-unnamed"
        };

        // Its keys were counted, so it is not passed over as holding nothing.
        let (message, remediation) = refusal_of_another_base(&vault, code).await?;

        for named in [BASE, &format!("records/{id}.sqlite"), &format!("records/{id}.primary")] {
            assert!(message.contains(named), "{named}: {message}");
        }
        for step in ["back", "stop the server", "remove"] {
            assert!(remediation.contains(step), "{step}: {remediation}");
        }
        let listed = findings(&server(&vault)?).await?;
        assert!(
            listed
                .iter()
                .any(|found| text(found, "message").contains(&id) && text(found, "message").contains(BASE)),
            "{listed:?}"
        );

        std::fs::remove_file(vault.marker(&id))?;
        if !lost {
            std::fs::remove_file(database_of(&vault, &id))?;
        }
        let created = ok(&server(&vault)?, "base_record_create", film()).await?;
        assert_eq!(created["key"], json!("BOOK-001"));
    }
    Ok(())
}

#[tokio::test]
async fn doctor_lists_a_marker_left_with_neither_its_base_nor_its_database() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let id = vault.database_id(SIDECAR)?;
    for file in [vault.path(BASE), vault.path(SIDECAR), database_of(&vault, &id)] {
        std::fs::remove_file(file)?;
    }

    let listed = findings(&server(&vault)?).await?;

    assert_eq!(listed.len(), 1, "{listed:?}");
    let message = text(&listed[0], "message");
    for named in [BASE, &format!("records/{id}.primary"), "records/database-missing"] {
        assert!(message.contains(named), "{named}: {message}");
    }
    Ok(())
}

#[tokio::test]
async fn a_database_that_never_held_a_key_does_not_outlive_its_base() -> Result<(), BoxError> {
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
        .filter(|line| !line.starts_with("database_id"))
        .flat_map(|line| [line, "\n"])
        .collect();
    vault.put("memory/books.md", &kept)?;
    std::fs::remove_file(vault.path(SIDECAR))?;

    let mut request = book("next");
    request["path"] = json!("memory/books.base");

    assert_eq!(
        refused(&server(&vault)?, "base_record_create", request).await?,
        "records/database-unnamed"
    );
    Ok(())
}

#[tokio::test]
async fn an_emptied_database_dropped_from_its_sidecar_still_guards_its_counted_keys() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let id = vault.database_id(SIDECAR)?;
    let server_now = server(&vault)?;
    for path in [FIRST, SECOND] {
        remove(&server_now, path).await?;
    }
    let patch = json!({"primary": null, "secondary": null, "database_id": null});
    ok(
        &server_now,
        "frontmatter_update",
        json!({"path": SIDECAR, "patch": patch}),
    )
    .await?;
    let write = json!({"path": "memory/reading/new.md", "content": note("new", "a")});
    ok(&server_now, "fs_write_file", write).await?;
    drop(server_now);
    assert_eq!(vault.markers()?, [(id.clone(), BASE.to_owned())]);

    std::fs::remove_file(database_of(&vault, &id))?;
    let read = json!({"path": "memory/reading/new.md"});
    assert_eq!(
        refused(&server(&vault)?, "fs_read_text_file", read.clone()).await?,
        "records/database-missing"
    );
    std::fs::remove_file(vault.marker(&id))?;
    ok(&server(&vault)?, "fs_read_text_file", read).await?;
    Ok(())
}
