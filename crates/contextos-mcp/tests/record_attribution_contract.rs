//! A database that cannot be read, or has gone, is still attributed to its base by its marker, so that a base which
//! lost its sidecar, or what the sidecar said, is never taken for a base of notes while that lasts.

mod support;

use contextos_mcp::ContextOsServer;
use serde_json::{Value, json};
use support::record_lost::{FIRST, SECOND, database_path, finding, noted};
use support::record_marked::{Fault, SIDECAR, state};
use support::record_notes::{read, redeclare, server};
use support::record_vault::{BoxError, RecordVault, book, note, ok, refused, sidecar};

fn write_second() -> Value {
    json!({"path": SECOND, "content": note("BOOK-002", "a")})
}

async fn assert_refused(server: &ContextOsServer, code: &str) -> Result<(), BoxError> {
    assert_eq!(
        refused(server, "fs_read_text_file", json!({"path": FIRST})).await?,
        code
    );
    assert_eq!(refused(server, "base_record_create", book("next")).await?, code);
    assert_eq!(refused(server, "fs_write_file", write_second()).await?, code);
    Ok(())
}

/// The two ways a base is left with nothing that names its database: without its sidecar, or with one that says
/// nothing of records.
fn forget(vault: &RecordVault, gone: bool) -> Result<(), BoxError> {
    if gone {
        Ok(std::fs::remove_file(vault.path(SIDECAR))?)
    } else {
        vault.put(SIDECAR, &sidecar(0, ""))
    }
}

#[tokio::test]
async fn a_base_that_lost_what_named_a_database_that_cannot_be_used_is_refused() -> Result<(), BoxError> {
    for gone in [true, false] {
        for fault in [Fault::Missing, Fault::Damaged] {
            let vault = noted().await?;
            let database = database_path(&vault)?;
            fault.put(&database)?;
            forget(&vault, gone)?;
            let before = state(&vault)?;

            assert_refused(&server(&vault)?, fault.code()).await?;

            assert_eq!(state(&vault)?, before, "{gone} {fault:?}");
        }
    }
    Ok(())
}

/// A lock is brief, so the question is asked again and answered for good once it can be.
#[tokio::test]
async fn a_base_that_lost_what_named_a_locked_database_is_refused_until_it_can_be_read() -> Result<(), BoxError> {
    for marked in [true, false] {
        let vault = noted().await?;
        let database = database_path(&vault)?;
        if !marked {
            std::fs::remove_file(vault.marker(&vault.database_id(SIDECAR)?))?;
        }
        forget(&vault, false)?;
        let holder = Fault::Locked.put(&database)?;
        let server = server(&vault)?;

        if marked {
            assert_eq!(
                refused(&server, "fs_read_text_file", json!({"path": FIRST})).await?,
                "records/database-busy"
            );
            assert_eq!(
                refused(&server, "fs_write_file", write_second()).await?,
                "records/database-busy"
            );
        } else {
            // Nothing says whose it is until it can be read.
            read(&server, FIRST).await?;
        }
        drop(holder);

        assert_refused(&server, "records/database-unnamed").await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_database_that_goes_missing_under_a_running_server_refuses_the_base_that_lost_its_name()
-> Result<(), BoxError> {
    let vault = noted().await?;
    let database = database_path(&vault)?;
    forget(&vault, false)?;
    let server = server(&vault)?;
    assert_refused(&server, "records/database-unnamed").await?;

    std::fs::remove_file(database)?;

    assert_refused(&server, "records/database-missing").await
}

#[tokio::test]
async fn a_stranded_sidecar_is_refused_once_its_database_can_be_read() -> Result<(), BoxError> {
    for marked in [true, false] {
        let vault = noted().await?;
        let database = database_path(&vault)?;
        if !marked {
            std::fs::remove_file(vault.marker(&vault.database_id(SIDECAR)?))?;
        }
        vault.rename("memory/reading.base", "memory/books.base")?;
        let holder = Fault::Locked.put(&database)?;
        let server = server(&vault)?;
        if marked {
            assert_eq!(
                refused(&server, "fs_read_text_file", json!({"path": FIRST})).await?,
                "records/database-busy"
            );
        } else {
            read(&server, FIRST).await?;
        }
        drop(holder);

        assert_eq!(
            refused(&server, "fs_write_file", write_second()).await?,
            "records/sidecar-stranded"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_base_that_went_back_to_notes_with_an_emptied_database_is_served() -> Result<(), BoxError> {
    let vault = noted().await?;
    let first = server(&vault)?;
    let kept = [vault.file(FIRST)?, vault.file(SECOND)?];
    for path in [FIRST, SECOND] {
        ok(&first, "fs_delete_file", json!({"path": path, "hard": true})).await?;
    }
    let id = vault.database_id(SIDECAR)?;
    redeclare(&vault, "primary: sqlite\nsecondary: notes\n", "")?;
    redeclare(&vault, &format!("database_id: {id}\n"), "")?;
    vault.put(FIRST, &kept[0])?;

    let server = server(&vault)?;

    assert_eq!(read(&server, FIRST).await?, kept[0]);
    let found = finding(&server, "record_database_unused").await?;
    assert!(
        found["action"]
            .as_str()
            .unwrap_or_default()
            .contains(&format!("{id}.primary")),
        "{found}"
    );
    Ok(())
}

#[tokio::test]
async fn markers_that_cannot_be_read_refuse_only_the_bases_that_must_consult_them() -> Result<(), BoxError> {
    let vault = noted().await?;
    vault.put("memory/films.base", "filters: file.inFolder(\"memory/films\")\n")?;
    vault.put("memory/films.md", &sidecar(0, "").replace("reading", "films"))?;
    vault.put("memory/films/a.md", "A film.\n")?;
    vault.put("memory/views.base", "filters: file.inFolder(\"memory/views\")\n")?;
    vault.put("memory/views/a.md", "A view.\n")?;
    vault.put("records-note.md", "x\n")?;
    std::fs::write(vault.marker("0123456789abcdef0123456789abcdef"), "not a base")?;
    let server = server(&vault)?;

    for (tool, arguments) in [
        ("fs_read_text_file", json!({"path": "memory/films/a.md"})),
        ("fs_write_file", json!({"path": "memory/films/b.md", "content": "B.\n"})),
    ] {
        assert_eq!(
            refused(&server, tool, arguments).await?,
            "records/invalid-marker",
            "{tool}"
        );
    }
    // The base that names its database, and a view with no sidecar, ask nothing of the markers.
    read(&server, FIRST).await?;
    ok(&server, "base_record_create", book("next")).await?;
    ok(&server, "fs_read_text_file", json!({"path": "memory/views/a.md"})).await?;
    let found = finding(&server, "record_databases").await?;
    assert!(
        found["message"]
            .as_str()
            .unwrap_or_default()
            .contains("records/invalid-marker"),
        "{found}"
    );
    Ok(())
}
