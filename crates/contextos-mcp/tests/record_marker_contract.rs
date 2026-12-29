//! A marker beside each primary database says which base it belongs to, so that a base whose sidecar no longer names
//! its database, or calls it a copy, is refused while that database cannot be used, rather than served as a base of
//! notes, a new base, or a copy to be built again.

mod support;

use contextos_mcp::ContextOsServer;
use serde_json::json;
use support::record_lost::{
    BASE, FIRST, SECOND, books, database_path, finding, findings, noted, rebuild, rebuilt, text,
};
use support::record_marked::{FAULTS, Fault, SIDECAR, called_a_copy, state, strip};
use support::record_notes::{NOTES, WITHOUT_NOTES, read, redeclare, server};
use support::record_vault::{BoxError, RecordVault, SQLITE, book, note, ok, refused, sidecar};

const BASE_NAME: &str = "memory/reading.base";

fn marked(vault: &RecordVault) -> Result<Vec<(String, String)>, BoxError> {
    Ok(vec![(vault.database_id(SIDECAR)?, BASE_NAME.to_owned())])
}

#[tokio::test]
async fn a_new_database_is_marked_and_a_lost_marker_returns_at_the_next_write() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", book("next")).await?;
    assert_eq!(vault.markers()?, marked(&vault)?);

    std::fs::remove_file(vault.marker(&vault.database_id(SIDECAR)?))?;
    ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
    assert_eq!(vault.markers()?, [] as [(String, String); 0], "a read writes nothing");
    ok(
        &server,
        "frontmatter_update",
        json!({"path": FIRST, "patch": {"pages": 2}}),
    )
    .await?;
    assert_eq!(vault.markers()?, marked(&vault)?);
    Ok(())
}

#[tokio::test]
async fn a_promoted_database_is_marked_and_a_copy_is_not() -> Result<(), BoxError> {
    let vault = RecordVault::declared("")?;
    vault.put("memory/reading/book-001.md", &note("BOOK-001", "next"))?;
    vault.put(
        SIDECAR,
        &sidecar(1, "secondary: sqlite\ntemplate: '[[templates/reading]]'\n"),
    )?;
    let server = server(&vault)?;
    assert_eq!(vault.markers()?, [] as [(String, String); 0]);

    redeclare(&vault, "secondary: sqlite", "primary: sqlite")?;
    ok(&server, "base_record_create", book("next")).await?;

    assert_eq!(vault.markers()?, marked(&vault)?);
    Ok(())
}

#[tokio::test]
async fn a_renamed_base_is_marked_under_its_new_name_at_its_next_write() -> Result<(), BoxError> {
    let vault = noted().await?;
    let id = vault.database_id(SIDECAR)?;
    vault.rename("memory/reading.base", "memory/books.base")?;
    vault.rename(SIDECAR, "memory/books.md")?;
    let server = server(&vault)?;

    let mut create = book("next");
    create["path"] = json!("memory/books.base");
    ok(&server, "base_record_create", create.clone()).await?;
    assert_eq!(vault.markers()?, [(id.clone(), "memory/books.base".to_owned())]);

    // So the new name is what it is known by when the sidecar no longer says.
    strip(&vault, "memory/books.md", "database_id")?;
    std::fs::remove_file(vault.state.path().join("records").join(format!("{id}.sqlite")))?;
    let restarted = self::server(&vault)?;
    assert_eq!(
        refused(&restarted, "base_record_create", create).await?,
        "records/database-missing"
    );
    assert_eq!(vault.databases()?, [] as [std::path::PathBuf; 0]);
    Ok(())
}

#[tokio::test]
async fn a_new_base_where_a_renamed_base_was_works_even_while_that_bases_database_cannot_be_used()
-> Result<(), BoxError> {
    let vault = noted().await?;
    let definition = vault.file("memory/reading.base")?;
    let database = database_path(&vault)?;
    vault.rename("memory/reading.base", "memory/books.base")?;
    vault.rename(SIDECAR, "memory/books.md")?;
    std::fs::remove_file(database)?;
    vault.put(
        "memory/reading.base",
        &definition.replace("memory/reading", "memory/films"),
    )?;
    vault.put(SIDECAR, &sidecar(0, SQLITE))?;
    let server = server(&vault)?;

    let created = ok(&server, "base_record_create", book("next")).await?;

    assert_eq!(created["key"], json!("BOOK-001"));
    assert_eq!(vault.databases()?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_running_server_sees_a_marker_spoilt_put_right_and_deleted() -> Result<(), BoxError> {
    let vault = noted().await?;
    let id = vault.database_id(SIDECAR)?;
    std::fs::remove_file(database_path(&vault)?)?;
    strip(&vault, SIDECAR, "database_id")?;
    let server = server(&vault)?;
    let request = json!({"path": FIRST});
    let missing = "records/database-missing";
    assert_eq!(refused(&server, "fs_read_text_file", request.clone()).await?, missing);

    let held = std::fs::read(vault.marker(&id))?;
    std::fs::write(vault.marker(&id), "nothing a marker says")?;
    assert_eq!(
        refused(&server, "fs_read_text_file", request.clone()).await?,
        "records/invalid-marker"
    );
    std::fs::write(vault.marker(&id), held)?;
    assert_eq!(refused(&server, "fs_read_text_file", request.clone()).await?, missing);

    // With the marker gone too the records are given up, and the notes are all there is.
    std::fs::remove_file(vault.marker(&id))?;
    ok(&server, "fs_read_text_file", request).await?;
    Ok(())
}

/// Every way of asking the reading base is refused with `code`, whether the server was running or has just started,
/// and nothing is changed by the asking.
async fn assert_refused_throughout(
    vault: &RecordVault,
    running: ContextOsServer,
    fault: Fault,
) -> Result<(), BoxError> {
    let database = vault.state.path().join("records");
    let id = vault.markers()?.first().ok_or("no marker")?.0.clone();
    let database = database.join(format!("{id}.sqlite"));
    let untouched = state(vault)?;
    let holder = fault.put(&database)?;
    let before = match holder {
        Some(_) => untouched,
        None => state(vault)?,
    };
    for server in [running, server(vault)?] {
        for (tool, arguments) in [
            ("fs_read_text_file", json!({"path": FIRST})),
            ("base_record_create", book("next")),
            (
                "fs_write_file",
                json!({"path": SECOND, "content": note("BOOK-002", "a")}),
            ),
        ] {
            assert_eq!(
                refused(&server, tool, arguments).await?,
                fault.code(),
                "{tool} {fault:?}"
            );
        }
    }
    drop(holder);
    assert_eq!(state(vault)?, before, "{fault:?}: something was created or changed");
    Ok(())
}

async fn assert_id_removed_refuses(declaration: &str) -> Result<(), BoxError> {
    for fault in FAULTS {
        let vault = books(declaration).await?;
        let running = server(&vault)?;
        ok(&running, "fs_read_text_file", json!({"path": FIRST})).await?;
        strip(&vault, SIDECAR, "database_id")?;

        assert_refused_throughout(&vault, running, fault).await?;
    }
    Ok(())
}

#[tokio::test]
async fn an_id_removed_while_the_database_cannot_be_used_refuses_a_base_with_notes() -> Result<(), BoxError> {
    assert_id_removed_refuses(NOTES).await
}

#[tokio::test]
async fn an_id_removed_while_the_database_cannot_be_used_refuses_a_base_without_notes() -> Result<(), BoxError> {
    assert_id_removed_refuses(WITHOUT_NOTES).await
}

#[tokio::test]
async fn a_sidecar_put_back_to_notes_without_its_id_refuses_a_base_whose_database_cannot_be_used()
-> Result<(), BoxError> {
    for fault in [Fault::Missing, Fault::Damaged] {
        let vault = noted().await?;
        let running = server(&vault)?;
        ok(&running, "fs_read_text_file", json!({"path": FIRST})).await?;
        vault.put(SIDECAR, &sidecar(2, ""))?;

        assert_refused_throughout(&vault, running, fault).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_primary_database_called_a_copy_again_is_not_built_again_from_the_notes() -> Result<(), BoxError> {
    for copied in [false, true] {
        // A locked database says what it is only once it is free, so nothing is known of it to assert here.
        for fault in [Fault::Missing, Fault::Damaged] {
            let vault = noted().await?;
            let running = server(&vault)?;
            ok(&running, "fs_read_text_file", json!({"path": FIRST})).await?;
            vault.put(SIDECAR, &called_a_copy(&vault)?)?;
            if copied {
                redeclare(
                    &vault,
                    "primary: sqlite\nsecondary: notes",
                    "primary: notes\nsecondary: sqlite",
                )?;
            }

            assert_refused_throughout(&vault, running, fault).await?;
        }
    }
    Ok(())
}

async fn assert_given_back(vault: &RecordVault, id: &str, server: &ContextOsServer) -> Result<(), BoxError> {
    assert_eq!(vault.database_id(SIDECAR)?, id);
    assert!(!vault.file(SIDECAR)?.contains("database_role"));
    assert!(read(server, FIRST).await?.contains("BOOK-001"));
    let created = ok(server, "base_record_create", book("next")).await?;
    assert_eq!(created["key"], json!("BOOK-003"));
    // A damaged file that was in its place is kept beside it.
    assert!(database_path(vault)?.is_file());
    Ok(())
}

#[tokio::test]
async fn doctor_reports_a_marked_loss_and_the_approved_rebuild_gives_the_id_back() -> Result<(), BoxError> {
    for copy_role in [false, true] {
        for (fault, kind) in [
            (Fault::Missing, "record_database_missing"),
            (Fault::Damaged, "record_database_damaged"),
        ] {
            let vault = noted().await?;
            let id = vault.database_id(SIDECAR)?;
            let database = database_path(&vault)?;
            if copy_role {
                vault.put(SIDECAR, &called_a_copy(&vault)?)?;
            } else {
                strip(&vault, SIDECAR, "database_id")?;
            }
            fault.put(&database)?;
            let server = server(&vault)?;

            let found = finding(&server, kind).await?;
            assert_eq!(text(&found, "status"), "fail", "{found}");
            assert!(text(&found, "message").contains(BASE), "{found}");
            assert!(text(&found, "action").contains("doctor_resolve"), "{found}");
            let all = findings(&server).await?;
            assert_eq!(all.len(), 1, "{copy_role} {fault:?} {all:?}");

            let preview = rebuild(&server, true).await?;
            assert!(text(&preview[0], "message").contains("would rebuild"), "{preview:?}");
            let (resolved, message) = rebuilt(&server).await?;
            assert!(resolved, "{message}");

            assert_given_back(&vault, &id, &server).await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn doctor_reports_a_marked_loss_that_the_sidecar_no_longer_declares() -> Result<(), BoxError> {
    let vault = noted().await?;
    let database = database_path(&vault)?;
    vault.put(SIDECAR, &sidecar(2, ""))?;
    Fault::Missing.put(&database)?;
    let server = server(&vault)?;

    let found = finding(&server, "record_database_missing").await?;

    assert_eq!(text(&found, "status"), "fail", "{found}");
    assert!(text(&found, "action").contains("primary: sqlite"), "{found}");
    let (resolved, message) = rebuilt(&server).await?;
    assert!(!resolved, "{message}");
    assert_eq!(vault.databases()?, [] as [std::path::PathBuf; 0]);
    Ok(())
}
