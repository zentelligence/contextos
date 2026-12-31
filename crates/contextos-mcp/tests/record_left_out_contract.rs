//! A listing, tree, or search from above a base whose records cannot be read says which base it left out, and record
//! times are given as file times are.

mod support;

use contextos_mcp::ContextOsServer;
use rmcp::ServiceExt;
use rmcp::model::{ReadResourceRequestParams, ResourceContents};
use serde_json::{Value, json};
use support::record_lost::{books, structured};
use support::record_marked::Fault;
use support::record_notes::{NOTES, WITHOUT_NOTES, server};
use support::record_vault::{BoxError, RecordVault, TEMPLATE, book, ok};

const BASE: &str = "memory/reading.base";

/// The tools asked about the folder above the base, each with the arguments it takes.
fn above() -> [(&'static str, Value); 4] {
    [
        ("fs_list_directory", json!({"path": "memory"})),
        ("fs_list_directory", json!({"path": "memory", "with_sizes": true})),
        ("fs_directory_tree", json!({"path": "memory"})),
        ("fs_search_files", json!({"path": "memory", "pattern": "**/*.md"})),
    ]
}

async fn library(declaration: &str) -> Result<RecordVault, BoxError> {
    let vault = books(declaration).await?;
    vault.put("memory/journal/day.md", "A day.\n")?;
    Ok(vault)
}

/// The code and path of each diagnostic.
fn named(body: &Value) -> Vec<(String, String)> {
    body["diagnostics"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|diagnostic| {
            let text = |field: &str| diagnostic[field].as_str().unwrap_or_default().to_owned();
            assert!(text("message").contains(BASE), "{diagnostic}");
            (text("code"), text("path"))
        })
        .collect()
}

async fn directory_resource(server: ContextOsServer, vault: &RecordVault) -> Result<Value, BoxError> {
    let name = vault
        .vault
        .path()
        .file_name()
        .ok_or("no vault name")?
        .to_string_lossy()
        .into_owned();
    let (server_stream, client_stream) = tokio::io::duplex(64 * 1024);
    let running = tokio::spawn(async move {
        let service = server.serve(server_stream).await?;
        service.waiting().await?;
        Ok::<(), BoxError>(())
    });
    let mut client = ().serve(client_stream).await?;
    let read = client
        .read_resource(ReadResourceRequestParams::new(format!("{name}://memory")))
        .await?;
    client.close().await?;
    running.await??;
    let ResourceContents::TextResourceContents { text, .. } = &read.contents[0] else {
        return Err("no listing".into());
    };
    Ok(serde_json::from_str(text)?)
}

#[tokio::test]
async fn each_base_left_out_of_a_listing_tree_or_search_is_named() -> Result<(), BoxError> {
    for declaration in [WITHOUT_NOTES, NOTES] {
        for trouble in [Some(Fault::Missing), Some(Fault::Damaged), None] {
            let vault = library(declaration).await?;
            let code = if let Some(fault) = trouble {
                fault.put(&vault.database())?;
                fault.code()
            } else {
                vault.put(
                    "templates/reading.md",
                    &TEMPLATE.replace("state: {type: text, required: true}", "state: {type: integer}"),
                )?;
                "records/column-changed"
            };
            let expected = vec![(code.to_owned(), BASE.to_owned())];
            let server = server(&vault)?;

            for (tool, arguments) in above() {
                let body = structured(&server, tool, arguments.clone()).await?;
                assert_eq!(named(&body), expected, "{declaration} {tool} {arguments}: {body}");
            }
            let elsewhere = structured(&server, "fs_list_directory", json!({"path": "memory/journal"})).await?;
            assert!(elsewhere.get("diagnostics").is_none(), "{elsewhere}");
            let listed = directory_resource(server, &vault).await?;
            assert_eq!(named(&listed), expected, "{declaration}: {listed}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_result_with_no_base_left_out_carries_nothing_more() -> Result<(), BoxError> {
    let vault = library(WITHOUT_NOTES).await?;
    let server = server(&vault)?;

    for (tool, arguments) in above() {
        let body = structured(&server, tool, arguments).await?;
        assert!(body.get("diagnostics").is_none(), "{tool}: {body}");
    }
    let listed = directory_resource(server, &vault).await?;
    assert!(listed.get("diagnostics").is_none(), "{listed}");
    Ok(())
}

#[tokio::test]
async fn the_diagnostics_of_a_listing_and_a_search_are_an_optional_part_of_their_output() -> Result<(), BoxError> {
    let vault = RecordVault::empty()?;
    let server = server(&vault)?;
    let (server_stream, client_stream) = tokio::io::duplex(256 * 1024);
    let running = tokio::spawn(async move {
        let service = server.serve(server_stream).await?;
        service.waiting().await?;
        Ok::<(), BoxError>(())
    });
    let mut client = ().serve(client_stream).await?;
    let tools = client.list_all_tools().await?;
    client.close().await?;
    running.await??;

    for name in ["fs_list_directory", "fs_search_files"] {
        let schema = tools
            .iter()
            .find(|tool| tool.name == name)
            .and_then(|tool| tool.output_schema.clone())
            .ok_or_else(|| format!("{name} has no output schema"))?;
        assert!(schema["properties"].get("diagnostics").is_some(), "{name}: {schema:?}");
        let required = schema.get("required").and_then(Value::as_array);
        assert!(
            required.is_none_or(|required| !required.contains(&json!("diagnostics"))),
            "{name}: {schema:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_records_times_are_given_in_utc_as_a_files_are() -> Result<(), BoxError> {
    let vault = RecordVault::declared(WITHOUT_NOTES)?;
    vault.put("memory/journal/day.md", "A day.\n")?;
    let mut config = vault.configured()?;
    config.server.timezone = Some("Australia/Sydney".to_owned());
    let server = ContextOsServer::try_from(config)?;
    ok(&server, "base_record_create", book("next")).await?;
    let utc = |time: &Value| time.as_str().is_some_and(|time| time.ends_with("+00:00:00"));

    for path in ["memory/reading/book-001.md", "memory/journal/day.md"] {
        let info = ok(&server, "fs_get_file_info", json!({"path": path})).await?;
        assert!(utc(&info["modified"]), "{info}");
        assert!(info["created"].is_null() || utc(&info["created"]), "{info}");
    }
    // A record directly in the folder listed, and one below it in a search of the whole tree.
    let listed = ok(
        &server,
        "fs_list_directory",
        json!({"path": "memory/reading", "with_sizes": true}),
    )
    .await?;
    let entries = listed["entries"].as_array().ok_or("no entries")?;
    assert!(entries.iter().all(|entry| utc(&entry["modified"])), "{listed}");
    Ok(())
}
