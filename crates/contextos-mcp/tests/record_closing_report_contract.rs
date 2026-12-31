//! A repair that was made is reported even when the doctor cannot then assess the configuration again.

mod support;

use contextos_mcp::ContextOsServer;
use serde_json::json;
use support::record_lost::{BASE, noted, resolve, structured};
use support::record_vault::{BoxError, RecordVault};

/// The base by its vault's name, which two vaults need.
fn named(vault: &RecordVault) -> Result<String, BoxError> {
    let name = vault
        .vault
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("unnamed")?;
    Ok(format!("{name}://{BASE}"))
}

#[tokio::test]
async fn a_rebuild_is_reported_when_the_closing_report_cannot_be_made() -> Result<(), BoxError> {
    let vault = noted().await?;
    let other = tempfile::Builder::new().prefix("other").tempdir()?;
    let mut config = vault.configured()?;
    // Kept outside the vault that is to go, since Windows removes no folder holding a file that is open.
    let kept = tempfile::tempdir()?;
    let mut second = RecordVault::config(other.path(), &kept.path().join("state"), &kept.path().join("sqlite"))?;
    config.vaults.append(&mut second.vaults);
    let server = ContextOsServer::try_from(config.clone())?;
    let database = vault.database();
    let server = vault.lose_under(server, |_| Ok(ContextOsServer::try_from(config)?))?;
    // The assessment reads every configured vault, and one of them has gone.
    other.close()?;

    let outcomes = resolve(&server, json!({"path": named(&vault)?})).await?;

    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    assert_eq!(outcomes[0]["resolved"], json!(true), "{outcomes:?}");
    let message = outcomes[0]["message"].as_str().unwrap_or_default();
    assert!(message.contains("rebuilt the records of"), "{message}");
    assert!(
        message.contains("warning: the closing doctor report could not be made"),
        "{message}"
    );
    assert!(database.is_file());
    Ok(())
}

#[tokio::test]
async fn the_report_of_such_a_call_says_it_could_not_be_made() -> Result<(), BoxError> {
    let vault = noted().await?;
    let other = tempfile::Builder::new().prefix("other").tempdir()?;
    let mut config = vault.configured()?;
    // Kept outside the vault that is to go, since Windows removes no folder holding a file that is open.
    let kept = tempfile::tempdir()?;
    let mut second = RecordVault::config(other.path(), &kept.path().join("state"), &kept.path().join("sqlite"))?;
    config.vaults.append(&mut second.vaults);
    let server = ContextOsServer::try_from(config.clone())?;
    let server = vault.lose_under(server, |_| Ok(ContextOsServer::try_from(config)?))?;
    other.close()?;

    let result = structured(&server, "doctor_resolve", json!({"path": named(&vault)?})).await?;

    assert_eq!(result["report"]["has_failures"], json!(true), "{result}");
    assert_eq!(result["report"]["checks"].as_array().map(Vec::len), Some(1), "{result}");
    Ok(())
}
