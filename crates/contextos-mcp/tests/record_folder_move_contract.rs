//! A folder of several bases moved by a tool takes every database's owner and marker with it, or none of them.

mod support;

use contextos_records::{DatabaseId, database_summary};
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
        ids.push(vault.database_id(&format!("bases/{name}.md"))?);
    }
    // A base that has nothing to do with the move, whose database is gone.
    vault.put("other/lost.base", "filters: file.inFolder(\"data/lost\")\n")?;
    vault.put(
        "other/lost.md",
        &sidecar(0, SQLITE).replace("reading.base|reading", "lost.base|lost"),
    )?;
    let request = json!({"path": "other/lost.base", "frontmatter": {"state": "a"}, "content": "Body.\n"});
    ok(&server, "base_record_create", request).await?;
    std::fs::remove_file(
        vault
            .state
            .path()
            .join(format!("records/{}.sqlite", vault.database_id("other/lost.md")?)),
    )?;
    Ok((vault, ids))
}

/// Every database's owner and marker name its base in `folder`, where its files are.
fn assert_all_in(vault: &RecordVault, ids: &[String], folder: &str) -> Result<(), BoxError> {
    let markers = vault.markers()?;
    for (name, id) in BASES.iter().zip(ids) {
        let base = format!("{folder}/{name}.base");
        assert!(vault.path(&base).is_file(), "{base}");
        assert!(markers.contains(&(id.clone(), base.clone())), "{base}: {markers:?}");
        let summary = database_summary(vault.state.path(), &DatabaseId::try_from(id.as_str())?)?;
        assert_eq!(summary.map(|summary| summary.owner.base), Some(base));
    }
    Ok(())
}

#[tokio::test]
async fn a_folder_of_bases_takes_every_database_with_it() -> Result<(), BoxError> {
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
async fn a_folder_move_that_one_base_cannot_follow_leaves_every_database_where_it_was() -> Result<(), BoxError> {
    for blocked in 0..BASES.len() {
        let (vault, ids) = shelf().await?;
        // The marker is written beside itself first, so a folder of that name stops it being replaced.
        let marker = vault.marker(&ids[blocked]);
        std::fs::create_dir(marker.with_extension("primary.new"))?;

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
