//! Refusals of a base's records that need a particular state of the vault or its database to be reached, which Unix
//! permissions make.

#![cfg(unix)]

mod support;

use serde_json::{Value, json};
use support::record_lost::{finding, noted, rebuild, text};
use support::record_notes::{WITHOUT_NOTES, server};
use support::record_vault::{BoxError, RecordVault, refused};

/// The database is made and marked, and the sidecar that would name it cannot be written.
#[tokio::test]
async fn a_new_database_whose_id_cannot_be_written_to_the_sidecar_says_so() -> Result<(), BoxError> {
    use std::os::unix::fs::PermissionsExt;

    let vault = RecordVault::declared(WITHOUT_NOTES)?;
    let server = server(&vault)?;
    let folder = vault.path("memory");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555))?;
    if std::fs::write(folder.join("probe"), "").is_ok() {
        // Permissions do not stop this user, so the state cannot be made.
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755))?;
        return Ok(());
    }

    let request = json!({"path": "memory/reading/book-001.md", "content": "---\nid: BOOK-001\nstate: next\n---\n"});
    let code = refused(&server, "fs_write_file", request).await;
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755))?;

    assert_eq!(code?, "records/stamp-failed");
    Ok(())
}

#[tokio::test]
async fn a_database_left_part_way_through_a_write_that_cannot_be_finished_is_reported() -> Result<(), BoxError> {
    use std::os::unix::fs::PermissionsExt;

    let vault = noted().await?;
    let database = vault.database();
    let mut journal = database.clone().into_os_string();
    journal.push("-journal");
    std::fs::write(&journal, [1_u8; 64])?;
    std::fs::set_permissions(&database, std::fs::Permissions::from_mode(0o444))?;
    if std::fs::OpenOptions::new().write(true).open(&database).is_ok() {
        return Ok(());
    }
    let server = server(&vault)?;

    let found = finding(&server, "record_database_unreadable").await?;
    let outcomes: Vec<Value> = rebuild(&server, false).await?;

    assert!(
        text(&found, "message").contains("records/database-interrupted"),
        "{found}"
    );
    assert_eq!(outcomes[0]["resolved"], json!(false), "{outcomes:?}");
    assert!(
        text(&outcomes[0], "message").contains("records/database-interrupted"),
        "{outcomes:?}"
    );
    Ok(())
}
