//! A base that lost its sidecar, or what the sidecar said, is known by the path the register holds for it, once the
//! register can be read.

mod support;

use serde_json::{Value, json};
use support::record_lost::{FIRST, SECOND, findings, noted};
use support::record_marked::{Fault, SIDECAR};
use support::record_notes::{read, redeclare, server};
use support::record_vault::{BoxError, book, note, ok, refused, sidecar};

fn write_second() -> Value {
    json!({"path": SECOND, "content": note("BOOK-002", "a")})
}

#[tokio::test]
async fn a_base_that_stopped_declaring_sqlite_while_the_database_was_locked_is_refused_once_it_can_be_read()
-> Result<(), BoxError> {
    let vault = noted().await?;
    let database = vault.database();
    vault.put(SIDECAR, &sidecar(0, ""))?;
    let holder = Fault::Locked.put(&database)?;
    let server = server(&vault)?;
    // Nothing says whose the path is until the register can be read.
    read(&server, FIRST).await?;

    drop(holder);

    for (tool, arguments) in [
        ("fs_read_text_file", json!({"path": FIRST})),
        ("base_record_create", book("next")),
        ("fs_write_file", write_second()),
    ] {
        assert_eq!(
            refused(&server, tool, arguments).await?,
            "records/primary-changed",
            "{tool}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_stranded_sidecar_is_refused_once_its_database_can_be_read() -> Result<(), BoxError> {
    let vault = noted().await?;
    let database = vault.database();
    vault.rename("memory/reading.base", "memory/books.base")?;
    let holder = Fault::Locked.put(&database)?;
    let server = server(&vault)?;
    read(&server, FIRST).await?;

    drop(holder);

    assert_eq!(
        refused(&server, "fs_write_file", write_second()).await?,
        "records/sidecar-stranded"
    );
    Ok(())
}

#[tokio::test]
async fn a_base_whose_records_were_all_deleted_goes_back_to_notes_by_hand() -> Result<(), BoxError> {
    let vault = noted().await?;
    let first = server(&vault)?;
    let kept = [vault.file(FIRST)?, vault.file(SECOND)?];
    for path in [FIRST, SECOND] {
        ok(&first, "fs_delete_file", json!({"path": path, "hard": true})).await?;
    }
    let id = vault.base_id(SIDECAR)?;
    redeclare(&vault, "primary: sqlite\nsecondary: notes\n", "")?;
    redeclare(&vault, &format!("base_id: {id}\n"), "")?;
    vault.put(FIRST, &kept[0])?;

    let server = server(&vault)?;

    assert_eq!(read(&server, FIRST).await?, kept[0]);
    let found = findings(&server).await?;
    assert!(found.iter().all(|check| check["status"] == "pass"), "{found:?}");
    Ok(())
}
