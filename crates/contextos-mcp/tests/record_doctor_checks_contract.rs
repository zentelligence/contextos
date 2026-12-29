//! The doctor's checks of a vault's files see the records that have no note, as the server's own readers do.

mod support;

use contextos_mcp::{ContextOsServer, DoctorReport};
use serde_json::{Value, json};
use support::record_lost::{books, database_path, files, structured};
use support::record_marked::{Fault, state};
use support::record_notes::{FIRST, NOTES, WITHOUT_NOTES, server};
use support::record_vault::{BoxError, RecordVault, TEMPLATE, book, ok};

async fn check(server: &ContextOsServer, kind: &str) -> Result<Value, BoxError> {
    let report = structured(server, "doctor", json!({})).await?;
    report["checks"]
        .as_array()
        .and_then(|checks| checks.iter().find(|check| check["kind"] == kind))
        .cloned()
        .ok_or_else(|| format!("no {kind} check in {report}").into())
}

fn message(check: &Value) -> &str {
    check["message"].as_str().unwrap_or_default()
}

/// Two books with no notes, in a server that has indexed the folder they are in.
async fn unnoted() -> Result<(RecordVault, ContextOsServer), BoxError> {
    let vault = RecordVault::declared(WITHOUT_NOTES)?;
    let server = server(&vault)?;
    for state in ["next", "read"] {
        ok(&server, "base_record_create", book(state)).await?;
    }
    ok(&server, "vault_index_rebuild", json!({"path": vault.vault.path()})).await?;
    Ok((vault, server))
}

#[tokio::test]
async fn the_index_of_a_folder_of_records_without_notes_is_current() -> Result<(), BoxError> {
    let (vault, server) = unnoted().await?;
    assert!(vault.file("memory/reading/index.md")?.contains("book-001"));
    let before = state(&vault)?;

    let found = check(&server, "managed_indexes").await?;

    assert_eq!(found["status"], "pass", "{found}");
    assert_eq!(state(&vault)?, before);
    Ok(())
}

#[tokio::test]
async fn frontmatter_and_duplicate_ids_are_checked_over_records_without_notes() -> Result<(), BoxError> {
    let (vault, server) = unnoted().await?;
    let on_disk = files(vault.vault.path())?
        .keys()
        .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
        .count();

    let frontmatter = check(&server, "frontmatter").await?;

    assert_eq!(message(&frontmatter), format!("{} markdown files scanned", on_disk + 2));
    let duplicates = check(&server, "duplicate_ids").await?;
    assert_eq!(
        message(&duplicates),
        "2 records checked across 1 bases, no duplicate ids",
        "{duplicates}"
    );
    Ok(())
}

#[tokio::test]
async fn record_conformance_is_checked_over_records_without_notes() -> Result<(), BoxError> {
    let (vault, server) = unnoted().await?;
    vault.put("templates/reading.md", &TEMPLATE.replace("type: book", "type: novel"))?;

    let found = check(&server, "record_conformance").await?;

    assert!(message(&found).contains("memory/reading/book-001.md"), "{found}");
    Ok(())
}

#[tokio::test]
async fn the_command_line_report_sees_them_too() -> Result<(), BoxError> {
    let (vault, server) = unnoted().await?;
    drop(server);

    let report = DoctorReport::try_from(&RecordVault::config(vault.vault.path(), vault.state.path())?)?;

    let printed = format!("{report:?}");
    assert!(!printed.contains("are stale"), "{printed}");
    Ok(())
}

/// The notes of a base that cannot be served are still files a person can correct.
#[tokio::test]
async fn a_refused_base_leaves_its_notes_checked_and_nothing_written() -> Result<(), BoxError> {
    for declaration in [NOTES, WITHOUT_NOTES] {
        let vault = books(declaration).await?;
        vault.put(FIRST, "---\nid: [\n---\n")?;
        Fault::Damaged.put(&database_path(&vault)?)?;
        let server = server(&vault)?;
        let before = state(&vault)?;

        let found = check(&server, "frontmatter").await?;

        assert!(message(&found).contains(FIRST), "{found}");
        assert_eq!(check(&server, "record_database_damaged").await?["status"], "fail");
        assert_eq!(state(&vault)?, before);
    }
    Ok(())
}
