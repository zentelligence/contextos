//! A folder of several bases moved by a tool has the register record where every one of them now is, or none of them.

mod support;

use serde_json::json;
use support::record_vault::{BoxError, RecordVault, SQLITE, TEMPLATE, call, ok, sidecar};

const BASES: [&str; 3] = ["films", "games", "reading"];

/// Three bases defined together in `bases`, each with one record in its own folder under `data`, and their ids in
/// the order the bases are named.
async fn shelf() -> Result<(RecordVault, Vec<String>), BoxError> {
    let vault = RecordVault::empty()?;
    vault.put("templates/reading.md", TEMPLATE)?;
    for name in BASES {
        vault.put(
            &format!("bases/{name}.base"),
            &format!("filters: file.inFolder(\"data/{name}\")\n"),
        )?;
        let declared = sidecar(0, SQLITE).replace("reading.base|reading", &format!("{name}.base|{name}"));
        vault.put(&format!("bases/{name}.md"), &declared)?;
    }
    let server = vault.server()?;
    let mut ids = Vec::new();
    for name in BASES {
        let request =
            json!({"path": format!("bases/{name}.base"), "frontmatter": {"state": "a"}, "content": "Body.\n"});
        ok(&server, "base_record_create", request).await?;
        ids.push(vault.base_id(&format!("bases/{name}.md"))?);
    }
    Ok((vault, ids))
}

/// The register records every base in `folder`, where its files are.
fn assert_all_in(vault: &RecordVault, ids: &[String], folder: &str) -> Result<(), BoxError> {
    let register = vault.register()?;
    let rows: Vec<(&str, &str)> = register
        .iter()
        .map(|row| (row.path.as_str(), row.id.as_str()))
        .collect();
    let expected: Vec<String> = BASES.iter().map(|name| format!("{folder}/{name}.base")).collect();
    for base in &expected {
        assert!(vault.path(base).is_file(), "{base}");
    }
    let expected: Vec<(&str, &str)> = expected
        .iter()
        .map(String::as_str)
        .zip(ids.iter().map(String::as_str))
        .collect();
    assert_eq!(rows, expected);
    Ok(())
}

#[tokio::test]
async fn a_folder_of_bases_takes_every_row_with_it() -> Result<(), BoxError> {
    let (vault, ids) = shelf().await?;

    ok(
        &vault.server()?,
        "fs_move_file",
        json!({"source": "bases", "destination": "definitions"}),
    )
    .await?;

    assert_all_in(&vault, &ids, "definitions")
}

#[tokio::test]
async fn a_folder_move_the_register_cannot_record_leaves_every_base_where_it_was() -> Result<(), BoxError> {
    for blocked in BASES {
        let (vault, ids) = shelf().await?;
        // The database refuses to record this one base's new path, after the files have moved.
        rusqlite::Connection::open(vault.database())?.execute_batch(&format!(
            "CREATE TRIGGER held BEFORE UPDATE OF path ON bases WHEN NEW.path = 'definitions/{blocked}.base' \
             BEGIN SELECT RAISE(ABORT, 'held'); END"
        ))?;

        let moving = json!({"source": "bases", "destination": "definitions"});
        let result = call(&vault.server()?, "fs_move_file", moving).await?;

        let body = result.structured_content.unwrap_or_default();
        assert_eq!(result.is_error, Some(true), "{body}");
        assert_ne!(body["code"], json!("fs/left-moved"), "{body}");
        assert!(!vault.path("definitions").exists(), "{body}");
        assert_all_in(&vault, &ids, "bases")?;
    }
    Ok(())
}
