//! Records of a SQLite-primary base, reached at their vault paths through the tools that work on files and notes.

mod support;

use serde_json::{Value, json};
use support::record_vault::{BoxError, READING_BASE, RecordVault, SQLITE, TEMPLATE, book, note, ok, refused, sidecar};

/// The text of every note below `folder`.
fn markdown_below(folder: &std::path::Path) -> Result<String, BoxError> {
    let mut text = String::new();
    for entry in std::fs::read_dir(folder)? {
        let path = entry?.path();
        if path.is_dir() {
            text.push_str(&markdown_below(&path)?);
        } else if path.extension().is_some_and(|extension| extension == "md") {
            text.push_str(&std::fs::read_to_string(path)?);
        }
    }
    Ok(text)
}

const FIRST: &str = "memory/reading/book-001.md";

#[tokio::test]
async fn a_created_record_is_held_in_the_database_and_reads_as_its_note() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = vault.server()?;

    let created = ok(&server, "base_record_create", book("next")).await?;

    assert_eq!(created["key"], json!("BOOK-001"));
    assert_eq!(created["path"], json!(FIRST));
    assert!(!vault.path(FIRST).exists(), "a record is not also a note");
    assert_eq!(vault.register()?.len(), 1);
    let stamped = vault.file("memory/reading.md")?;
    let id = vault.base_id("memory/reading.md")?;
    assert!(vault.database().is_file());
    let register = vault.register()?;
    assert_eq!(register.len(), 1);
    assert_eq!(register[0].id, id, "the row is the one the sidecar's id names");
    assert_eq!(register[0].path, "memory/reading.base");
    assert_eq!(register[0].role, contextos_records::BaseRole::Primary);
    assert!(
        !vault.state.path().join("bases.sqlite").exists(),
        "the database is kept apart from the state"
    );
    assert!(
        stamped.contains("BOOK: 0"),
        "the database counts the keys, not the sidecar: {stamped}"
    );
    assert!(stamped.contains("last_create: t0"), "{stamped}");
    assert_eq!(created["sidecar_path"], json!("memory/reading.md"));
    let second = ok(&server, "base_record_create", book("next")).await?;
    assert_eq!(second["key"], json!("BOOK-002"));
    assert_eq!(
        vault.file("memory/reading.md")?,
        stamped,
        "a create leaves the sidecar alone"
    );
    let read = ok(&server, "frontmatter_read", json!({"path": FIRST})).await?;
    assert_eq!(read["content_hash"], created["content_hash"]);
    assert_eq!(read["frontmatter"]["id"], json!("BOOK-001"));
    assert_eq!(read["frontmatter"]["type"], json!("book"));
    assert_eq!(read["frontmatter"]["pages"], json!(10));
    let info = ok(&server, "fs_get_file_info", json!({"path": FIRST})).await?;
    assert_eq!(info["content_hash"], created["content_hash"]);
    Ok(())
}

#[tokio::test]
async fn writing_the_text_that_was_read_changes_nothing() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = vault.server()?;
    let path = "memory/reading/shelf/dune.md";
    let submitted =
        "---\nauthors: [Frank Herbert]\nstate: 'next'\ntitle: \"2024\"\nid: dune\ndue: 2026-12-29\n---\nA body.\n";
    ok(&server, "fs_write_file", json!({"path": path, "content": submitted})).await?;
    let first = ok(&server, "fs_read_text_file", json!({"path": path})).await?;

    let written = ok(
        &server,
        "fs_write_file",
        json!({"path": path, "content": first["content"], "expected_hash": first["content_hash"]}),
    )
    .await?;
    let second = ok(&server, "fs_read_text_file", json!({"path": path})).await?;

    assert_eq!(written["content_hash"], first["content_hash"]);
    assert_eq!(second["content"], first["content"]);
    assert_eq!(
        second["version"], first["version"],
        "nothing was written the second time"
    );
    let read = ok(&server, "frontmatter_read", json!({"path": path})).await?;
    assert_eq!(read["frontmatter"]["title"], json!("2024"));
    assert_eq!(read["frontmatter"]["due"], json!("2026-12-29"));
    assert!(!vault.path("memory/reading").exists() || !vault.path(path).exists());
    Ok(())
}

#[tokio::test]
async fn records_are_listed_found_and_queried_like_files() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = vault.server()?;
    ok(&server, "base_record_create", book("next")).await?;
    ok(&server, "base_record_create", book("done")).await?;

    let listed = ok(&server, "fs_list_directory", json!({"path": "memory/reading"})).await?;
    assert!(listed.to_string().contains("book-002.md"), "{listed}");
    let found = ok(
        &server,
        "fs_search_files",
        json!({"path": ".", "pattern": "**/book-*.md"}),
    )
    .await?;
    assert!(found.to_string().contains(FIRST), "{found}");
    let tree = ok(&server, "fs_directory_tree", json!({"path": "memory"})).await?;
    assert!(tree.to_string().contains("book-001.md"), "{tree}");
    let many = ok(&server, "fs_read_multiple_files", json!({"paths": [FIRST]})).await?;
    assert!(many.to_string().contains("BOOK-001"), "{many}");
    let attached = support::record_vault::call(&server, "fs_attach_file", json!({"path": FIRST})).await?;
    assert_eq!(attached.is_error, Some(false), "{attached:?}");

    let view = ok(&server, "base_query", json!({"path": "memory/reading.base"})).await?;
    // The folder's managed index is a note the view's filters select too, as it is for a base of notes.
    assert_eq!(view["matched"], json!(3), "{view}");
    for key in ["BOOK-001", "BOOK-002"] {
        assert!(
            view["content"].as_str().is_some_and(|rows| rows.contains(key)),
            "{view}"
        );
    }
    let by_id = ok(
        &server,
        "base_query",
        json!({"path": "memory/reading.base", "ids": ["BOOK-002"], "include_content": true}),
    )
    .await?;
    assert_eq!(
        by_id["records"][0]["path"],
        json!("memory/reading/book-002.md"),
        "{by_id}"
    );
    let filtered = ok(
        &server,
        "base_query",
        json!({"definition": {
            "filters": "file.inFolder(\"memory/reading\") && state == \"done\"",
            "order": ["id"]
        }}),
    )
    .await?;
    assert_eq!(filtered["matched"], json!(1), "{filtered}");
    Ok(())
}

#[tokio::test]
async fn records_are_updated_linked_moved_and_deleted_by_path() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    vault.put(
        "memory/reading.md",
        &sidecar(0, &format!("{SQLITE}link_fields:\n  related: {{}}\n")),
    )?;
    vault.put(
        "templates/reading.md",
        &support::record_vault::TEMPLATE.replace("columns:\n", "columns:\n  related: {type: list}\n"),
    )?;
    let mut config = vault.configured()?;
    config.vaults[0].git.destructive_delete = true;
    let server = contextos_mcp::ContextOsServer::try_from(config)?;
    ok(&server, "base_record_create", book("next")).await?;
    ok(&server, "base_record_create", book("next")).await?;

    ok(
        &server,
        "frontmatter_update",
        json!({"path": FIRST, "patch": {"state": "reading"}}),
    )
    .await?;
    let read = ok(&server, "frontmatter_read", json!({"path": FIRST})).await?;
    assert_eq!(read["frontmatter"]["state"], json!("reading"));
    ok(
        &server,
        "note_update",
        json!({"path": FIRST, "body": "Rewritten.\n", "expected_hash": read["content_hash"]}),
    )
    .await?;
    ok(
        &server,
        "fs_edit_file",
        json!({"path": FIRST, "edits": [{"old_text": "Rewritten.", "new_text": "Edited."}]}),
    )
    .await?;
    ok(
        &server,
        "frontmatter_link",
        json!({"path": FIRST, "operations": [{"op": "add", "field": "related", "target": "memory/reading/book-002.md"}]}),
    )
    .await?;
    let text = ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
    let content = text["content"].as_str().unwrap_or_default();
    assert!(content.contains("Edited."), "{content}");
    assert!(content.contains("book-002"), "{content}");

    let moved = "memory/reading/done/book-001.md";
    ok(&server, "fs_move_file", json!({"source": FIRST, "destination": moved})).await?;
    assert!(!vault.path(moved).exists());
    ok(&server, "fs_read_text_file", json!({"path": moved})).await?;
    assert_eq!(
        refused(&server, "fs_read_text_file", json!({"path": FIRST})).await?,
        "path/not-found"
    );
    assert_eq!(
        refused(
            &server,
            "fs_move_file",
            json!({"source": moved, "destination": "elsewhere/book-001.md"})
        )
        .await?,
        "records/move-unsupported"
    );

    ok(&server, "fs_delete_file", json!({"path": moved, "hard": true})).await?;
    assert_eq!(
        refused(&server, "fs_read_text_file", json!({"path": moved})).await?,
        "path/not-found"
    );
    Ok(())
}

#[tokio::test]
async fn a_record_its_columns_refuse_reserves_no_key_and_writes_nothing() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = vault.server()?;
    let before = vault.file("memory/reading.md")?;

    for frontmatter in [
        json!({"state": "next", "colour": "red"}),
        json!({"state": "next", "pages": "many"}),
        json!({"pages": 1}),
    ] {
        let code = refused(
            &server,
            "base_record_create",
            json!({"path": "memory/reading.base", "frontmatter": frontmatter, "content": ""}),
        )
        .await?;
        assert_eq!(code, "io/record-field");
    }

    assert_eq!(vault.file("memory/reading.md")?, before);
    assert!(!vault.database().exists(), "a refused record creates nothing");
    assert!(!vault.path("memory/reading").exists());
    for content in ["no frontmatter\n", "---\nstate: next\n---\n"] {
        let code = refused(
            &server,
            "fs_write_file",
            json!({"path": "memory/reading/x.md", "content": content}),
        )
        .await?;
        assert_eq!(code, "io/record-field");
    }
    assert!(!vault.path("memory/reading/x.md").exists());
    assert_eq!(
        refused(
            &server,
            "base_record_create",
            json!({"path": "memory/reading.base", "frontmatter": {"state": "a"}, "content": "", "folder": "/elsewhere"}),
        )
        .await?,
        "records/outside-scope"
    );
    assert_eq!(vault.file("memory/reading.md")?, before);
    let created = ok(&server, "base_record_create", book("next")).await?;
    assert_eq!(created["key"], json!("BOOK-001"), "a refused record spends no number");
    Ok(())
}

#[tokio::test]
async fn record_keys_stay_unique_and_catch_up_with_records_written_by_path() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = vault.server()?;
    ok(
        &server,
        "fs_write_file",
        json!({"path": FIRST, "content": note("BOOK-001", "next")}),
    )
    .await?;

    let result = support::record_vault::call(&server, "base_record_create", book("done")).await?;
    let created = result.structured_content.unwrap_or(Value::Null);
    assert_eq!(created["key"], json!("BOOK-002"), "{created}");

    let mut again = book("done");
    again["unique_fields"] = json!(["state"]);
    assert_eq!(
        refused(&server, "base_record_create", again).await?,
        "io/duplicate-record"
    );
    assert_eq!(
        refused(
            &server,
            "fs_write_file",
            json!({"path": "memory/reading/other.md", "content": note("book-001", "next")}),
        )
        .await?,
        "records/duplicate-id"
    );
    Ok(())
}

#[tokio::test]
async fn two_servers_on_one_vault_see_each_others_records() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let first = vault.server()?;
    let second = vault.server()?;
    assert_eq!(
        refused(&second, "fs_read_text_file", json!({"path": FIRST})).await?,
        "path/not-found"
    );

    ok(&first, "base_record_create", book("next")).await?;
    let created = ok(&second, "base_record_create", book("next")).await?;

    assert_eq!(created["key"], json!("BOOK-002"));
    ok(
        &first,
        "fs_read_text_file",
        json!({"path": "memory/reading/book-002.md"}),
    )
    .await?;
    ok(&second, "fs_read_text_file", json!({"path": FIRST})).await?;
    Ok(())
}

#[tokio::test]
async fn a_base_one_server_makes_is_known_to_another_already_running() -> Result<(), BoxError> {
    let vault = RecordVault::empty()?;
    let first = vault.server()?;
    let second = vault.server()?;
    // The second server has looked for bases before there are any.
    ok(&second, "fs_list_directory", json!({"path": "."})).await?;
    vault.put("templates/reading.md", TEMPLATE)?;
    vault.put("memory/reading.base", READING_BASE)?;
    vault.put("memory/reading.md", &sidecar(0, SQLITE))?;
    ok(&first, "base_record_create", book("next")).await?;

    ok(&second, "fs_read_text_file", json!({"path": FIRST})).await?;
    ok(
        &second,
        "fs_write_file",
        json!({"path": "memory/reading/book-007.md", "content": note("BOOK-007", "next")}),
    )
    .await?;

    assert!(!vault.path("memory/reading/book-007.md").exists());
    ok(
        &first,
        "fs_read_text_file",
        json!({"path": "memory/reading/book-007.md"}),
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_lost_database_is_refused_and_never_replaced() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = vault.server()?;
    ok(&server, "base_record_create", book("next")).await?;
    let before = vault.file("memory/reading.md")?;
    let server = vault.lose_under(server, RecordVault::server)?;

    for (server, other) in [(server, "memory/other.md"), (vault.server()?, "memory/another.md")] {
        for (tool, arguments) in [
            ("base_record_create", book("next")),
            ("fs_read_text_file", json!({"path": FIRST})),
            (
                "fs_write_file",
                json!({"path": FIRST, "content": note("BOOK-001", "a")}),
            ),
            ("fs_list_directory", json!({"path": "memory/reading"})),
            ("base_query", json!({"path": "memory/reading.base"})),
            (
                "base_query",
                json!({"path": "memory/reading.base", "ids": ["BOOK-001"]}),
            ),
            ("fs_search_files", json!({"path": "memory/reading", "pattern": "*.md"})),
        ] {
            assert_eq!(
                refused(&server, tool, arguments).await?,
                "records/database-missing",
                "{tool}"
            );
        }
        ok(&server, "fs_write_file", json!({"path": other, "content": "Fine.\n"})).await?;
    }
    assert!(!vault.database().exists());
    assert_eq!(vault.file("memory/reading.md")?, before);
    assert!(!vault.path(FIRST).exists());
    Ok(())
}

#[tokio::test]
async fn a_vault_moved_without_its_state_directory_keeps_its_records() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = vault.server()?;
    ok(&server, "base_record_create", book("next")).await?;
    let elsewhere = tempfile::Builder::new().prefix("state").tempdir()?;

    let moved = contextos_mcp::ContextOsServer::try_from(RecordVault::config(
        vault.vault.path(),
        elsewhere.path(),
        vault.sqlite.path(),
    )?)?;

    let created = ok(&moved, "base_record_create", book("next")).await?;
    assert_eq!(created["key"], json!("BOOK-002"));
    Ok(())
}

#[tokio::test]
async fn a_vault_looking_in_another_database_folder_does_not_start_an_empty_database() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = vault.server()?;
    ok(&server, "base_record_create", book("next")).await?;
    let elsewhere = tempfile::Builder::new().prefix("sqlite").tempdir()?;

    let moved = contextos_mcp::ContextOsServer::try_from(RecordVault::config(
        vault.vault.path(),
        vault.state.path(),
        elsewhere.path(),
    )?)?;

    assert_eq!(
        refused(&moved, "base_record_create", book("next")).await?,
        "records/database-missing"
    );
    assert_eq!(std::fs::read_dir(elsewhere.path())?.count(), 0);
    Ok(())
}

#[tokio::test]
async fn a_base_with_a_note_that_cannot_be_held_is_not_given_a_database() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    vault.put("memory/reading.md", &sidecar(1, SQLITE))?;
    let unfit = "---\ntitle: A book\n---\nNo id and no state.\n";
    vault.put(FIRST, unfit)?;
    let server = vault.server()?;

    for (tool, arguments) in [
        ("base_record_create", book("next")),
        (
            "fs_write_file",
            json!({"path": "memory/reading/new.md", "content": note("new", "a")}),
        ),
    ] {
        assert_eq!(
            refused(&server, tool, arguments).await?,
            "records/import-incomplete",
            "{tool}"
        );
    }
    ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;

    assert!(!vault.database().exists());
    assert_eq!(vault.file(FIRST)?, unfit);
    assert!(!vault.path("memory/reading/new.md").exists());
    Ok(())
}

#[tokio::test]
async fn a_base_declared_after_the_server_started_is_noticed() -> Result<(), BoxError> {
    let vault = RecordVault::empty()?;
    vault.put("templates/reading.md", support::record_vault::TEMPLATE)?;
    let server = vault.server()?;
    ok(
        &server,
        "fs_write_file",
        json!({"path": "memory/start.md", "content": "Start.\n"}),
    )
    .await?;

    ok(
        &server,
        "base_create",
        json!({
            "path": "memory/reading.base",
            "definition": {"filters": "file.inFolder(\"memory/reading\")", "views": [{"type": "table", "name": "All"}]},
            "key_prefix": "BOOK"
        }),
    )
    .await?;
    ok(
        &server,
        "frontmatter_update",
        json!({"path": "memory/reading.md", "patch": {"primary": "sqlite", "template": "[[templates/reading]]"}}),
    )
    .await?;
    ok(&server, "base_record_create", book("next")).await?;

    assert!(!vault.path(FIRST).exists());
    assert_eq!(vault.register()?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_sidecar_edited_outside_the_server_is_noticed_at_the_next_write() -> Result<(), BoxError> {
    let vault = RecordVault::declared("")?;
    let server = vault.server()?;
    ok(
        &server,
        "base_record_create",
        json!({"path": "memory/reading.base", "frontmatter": {}, "content": ""}),
    )
    .await?;
    assert!(vault.path(FIRST).exists(), "a notes base writes notes");

    std::fs::remove_file(vault.path(FIRST))?;
    vault.put("memory/reading.md", &sidecar(0, SQLITE))?;
    ok(&server, "base_record_create", book("next")).await?;

    assert!(!vault.path(FIRST).exists());
    assert_eq!(vault.register()?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn record_writes_are_logged_and_versioned_without_warnings() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let mut config = vault.configured()?;
    config.vaults[0].git.enabled = true;
    config.vaults[0].git.destructive_delete = true;
    config.vaults[0].search.text = true;
    config.vaults[0].search.graph = true;
    let server = contextos_mcp::ContextOsServer::try_from(config)?;
    ok(&server, "git_init", json!({})).await?;
    server.flush_git()?;

    ok(&server, "base_record_create", book("next")).await?;
    ok(
        &server,
        "frontmatter_update",
        json!({"path": FIRST, "patch": {"state": "done"}}),
    )
    .await?;
    let moved = "memory/reading/done/book-001.md";
    ok(&server, "fs_move_file", json!({"source": FIRST, "destination": moved})).await?;
    ok(&server, "fs_delete_file", json!({"path": moved, "hard": true})).await?;
    server.flush_substrates()?;

    let status = ok(&server, "git_status", json!({})).await?;
    let text = status.to_string();
    assert!(!text.contains("book-001"), "{text}");
    let logged = markdown_below(&vault.path("memory/log"))?;
    assert!(logged.contains("memory/reading/book-001"), "{logged}");
    Ok(())
}

/// A sidecar that lists its prefixes, which a base of records may since the database holds the counters.
fn listed(prefixes: &str) -> String {
    format!(
        "---\nkey_prefix: BOOK\nkey_format: \"{{key_prefix}}-{{key_id}}\"\nkey_prefixes: {prefixes}\nlast_create: t0\nlast_update: t0\n{SQLITE}---\n"
    )
}

#[tokio::test]
async fn a_number_is_never_assigned_again_and_a_new_prefix_starts_from_what_is_stored() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    vault.put("memory/reading.md", &listed("[BOOK]"))?;
    let server = vault.server()?;
    ok(
        &server,
        "fs_write_file",
        json!({"path": "memory/reading/loose.md", "content": note("ZINE-007", "next")}),
    )
    .await?;
    ok(&server, "base_record_create", book("next")).await?;
    ok(&server, "fs_delete_file", json!({"path": FIRST})).await?;

    let again = ok(&server, "base_record_create", book("next")).await?;
    let text = vault.file("memory/reading.md")?;
    vault.put(
        "memory/reading.md",
        &text
            .replace("- BOOK\n", "- BOOK\n- ZINE\n")
            .replace("[BOOK]", "[BOOK, ZINE]"),
    )?;
    let mut zine = book("next");
    zine["prefix"] = json!("ZINE");
    let added = ok(&server, "base_record_create", zine).await?;

    assert_eq!(again["key"], json!("BOOK-002"));
    assert_eq!(added["key"], json!("ZINE-008"));
    Ok(())
}

#[tokio::test]
async fn a_file_cannot_take_the_place_of_a_record_folder_or_lie_inside_a_record() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = vault.server()?;
    let record = "memory/reading/a_%/dune.md";
    let text = "---\nid: dune\nstate: next\ntitle: Dune\n---\n";
    ok(&server, "fs_write_file", json!({"path": record, "content": text})).await?;

    for (path, code) in [
        ("memory/reading/a_%", "io/filesystem"),
        ("memory/reading", "io/filesystem"),
        ("memory/reading/a_%/dune.md/part.txt", "path/not-a-directory"),
    ] {
        let refusal = refused(&server, "fs_write_file", json!({"path": path, "content": "x"})).await?;
        assert_eq!(refusal, code, "{path}");
    }
    // Neighbours that only a pattern or a shorter prefix would take for the folder.
    for path in ["memory/reading/ab", "memory/read"] {
        ok(&server, "fs_write_file", json!({"path": path, "content": "x"})).await?;
    }
    // A base whose database cannot be read is left out, and costs other files nothing.
    let server = vault.lose_under(server, RecordVault::server)?;
    ok(
        &server,
        "fs_write_file",
        json!({"path": "notes/plain.md", "content": "x\n"}),
    )
    .await?;
    Ok(())
}
