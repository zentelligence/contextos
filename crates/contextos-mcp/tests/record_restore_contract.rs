//! `git_restore` over the notes generated from records: the record goes back to the restored text and its note with
//! it. A note edited since is covered beside the other edited notes, whose text goes to the platform trash.

mod support;

use contextos_mcp::ContextOsServer;
use serde_json::{Value, json};
use support::record_notes::{FIRST, NOTES, SECOND, read};
use support::record_vault::{BoxError, RecordVault, book, call, ok};

/// Two books with their notes, committed, and then both changed; with the commit.
async fn changed_books() -> Result<(RecordVault, ContextOsServer, String), BoxError> {
    let vault = RecordVault::declared(NOTES)?;
    let mut config = vault.configured()?;
    config.vaults[0].git.enabled = true;
    let server = ContextOsServer::try_from(config)?;
    ok(&server, "git_init", json!({})).await?;
    for _ in 0..2 {
        ok(&server, "base_record_create", book("next")).await?;
    }
    server.flush_git()?;
    let repository = git2::Repository::open(vault.vault.path())?;
    let baseline = repository.head()?.peel_to_commit()?.id().to_string();
    for path in [FIRST, SECOND] {
        ok(
            &server,
            "frontmatter_update",
            json!({"path": path, "patch": {"state": "done"}}),
        )
        .await?;
    }
    server.flush_git()?;
    Ok((vault, server, baseline))
}

async fn restore(server: &ContextOsServer, path: &str, reference: &str) -> Result<(bool, Value), BoxError> {
    let result = call(server, "git_restore", json!({"path": path, "ref": reference})).await?;
    Ok((
        result.is_error == Some(true),
        result.structured_content.unwrap_or(Value::Null),
    ))
}

#[tokio::test]
async fn restoring_generated_notes_restores_their_records() -> Result<(), BoxError> {
    for path in [FIRST, "memory/reading"] {
        let (vault, server, baseline) = changed_books().await?;

        let (failed, body) = restore(&server, path, &baseline).await?;

        assert!(!failed, "{path}: {body}");
        assert!(read(&server, FIRST).await?.contains("state: next"), "{path}");
        assert_eq!(read(&server, FIRST).await?, vault.file(FIRST)?, "{path}");
        let second = read(&server, SECOND).await?;
        assert_eq!(second.contains("state: next"), path != FIRST, "{path}: {second}");
        assert_eq!(second, vault.file(SECOND)?, "{path}");
    }
    Ok(())
}

/// A commit waiting its turn keeps the database open after the server has gone, and Windows removes no file that is.
#[cfg(unix)]
#[tokio::test]
async fn a_restore_over_a_base_whose_database_is_gone_says_so_and_how_to_mend_it() -> Result<(), BoxError> {
    let (vault, server, baseline) = changed_books().await?;
    std::fs::remove_file(vault.database())?;

    let (failed, body) = restore(&server, FIRST, &baseline).await?;

    assert!(failed, "{body}");
    assert_eq!(body["code"], json!("records/database-missing"), "{body}");
    assert!(
        body["remediation"]
            .as_str()
            .is_some_and(|text| text.starts_with("Restore bases.sqlite")),
        "{body}"
    );
    Ok(())
}
