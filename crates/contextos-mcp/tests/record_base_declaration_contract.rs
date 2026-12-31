//! Which paths a SQLite base's records take up, and what happens when a base's declaration cannot be used: its folder
//! refuses with a stable code, nothing is written there as a note, and the rest of the vault is unaffected.

mod support;

use serde_json::json;
use support::record_vault::{
    BoxError, READING_BASE, RecordVault, SQLITE, TEMPLATE, book, call, note, ok, refused, sidecar,
};

/// A server that allows folders to be deleted outright, which is the only way a folder of records is deleted.
fn destructive(vault: &RecordVault) -> Result<contextos_mcp::ContextOsServer, BoxError> {
    let mut config = vault.configured()?;
    config.vaults[0].git.destructive_delete = true;
    Ok(contextos_mcp::ContextOsServer::try_from(config)?)
}

const NEW: &str = "memory/reading/new.md";

/// Every way into the base's folder is refused with `code`, and the vault around it works.
async fn assert_folder_refused(vault: &RecordVault, code: &str) -> Result<(), BoxError> {
    let server = vault.server()?;
    for (tool, arguments) in [
        ("base_record_create", book("next")),
        ("fs_write_file", json!({"path": NEW, "content": note("new", "a")})),
        (
            "note_create",
            json!({"path": NEW, "frontmatter": {"id": "new", "state": "a"}, "content": ""}),
        ),
        ("fs_read_text_file", json!({"path": NEW})),
        ("fs_list_directory", json!({"path": "memory/reading"})),
        ("base_query", json!({"path": "memory/reading.base"})),
    ] {
        assert_eq!(refused(&server, tool, arguments).await?, code, "{tool}");
    }
    // Indexing may still warn about a damaged sidecar, as it does for any note; the write itself stands.
    let aside = call(
        &server,
        "fs_write_file",
        json!({"path": "memory/aside.md", "content": "Aside.\n"}),
    )
    .await?;
    assert_eq!(aside.is_error, Some(false), "{aside:?}");
    ok(&server, "fs_list_directory", json!({"path": "memory"})).await?;
    ok(
        &server,
        "fs_search_files",
        json!({"path": ".", "pattern": "**/aside.md"}),
    )
    .await?;
    assert!(!vault.path(NEW).exists(), "nothing was written as a note");
    assert!(!vault.database().exists());
    Ok(())
}

#[tokio::test]
async fn a_malformed_sidecar_refuses_the_folder() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    vault.put("memory/reading.md", "---\nprimary: sqlite\n  : [\n---\n")?;

    assert_folder_refused(&vault, "records/invalid-declaration").await
}

#[tokio::test]
async fn an_unknown_store_refuses_the_folder() -> Result<(), BoxError> {
    let vault = RecordVault::declared("primary: postgres\n")?;

    assert_folder_refused(&vault, "format/base-sidecar").await
}

#[tokio::test]
async fn a_base_of_records_with_no_template_refuses_the_folder() -> Result<(), BoxError> {
    let vault = RecordVault::declared("primary: sqlite\n")?;

    assert_folder_refused(&vault, "format/base-sidecar").await
}

#[tokio::test]
async fn an_unresolvable_template_refuses_the_folder() -> Result<(), BoxError> {
    let vault = RecordVault::declared("primary: sqlite\ntemplate: '[[templates/absent]]'\n")?;

    assert_folder_refused(&vault, "format/series-template").await
}

#[tokio::test]
async fn a_template_without_columns_refuses_the_folder() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    vault.put("templates/reading.md", "---\ntype: book\n---\n")?;

    assert_folder_refused(&vault, "format/record-columns").await
}

#[tokio::test]
async fn a_secondary_store_other_than_sqlite_beside_notes_is_refused() -> Result<(), BoxError> {
    let vault = RecordVault::declared("primary: notes\nsecondary: notes\n")?;

    assert_folder_refused(&vault, "records/secondary-unsupported").await
}

#[tokio::test]
async fn a_base_whose_records_the_database_holds_cannot_quietly_go_back_to_notes() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = vault.server()?;
    ok(&server, "base_record_create", book("next")).await?;
    let id = vault.base_id("memory/reading.md")?;
    vault.put("memory/reading.md", &sidecar(0, &format!("base_id: {id}\n")))?;

    for (tool, arguments) in [
        ("base_record_create", book("next")),
        ("fs_list_directory", json!({"path": "memory/reading"})),
        ("base_query", json!({"path": "memory/reading.base"})),
    ] {
        assert_eq!(
            refused(&server, tool, arguments).await?,
            "records/primary-changed",
            "{tool}"
        );
    }
    assert!(!vault.path(NEW).exists(), "nothing was written as a note");
    Ok(())
}

#[tokio::test]
async fn filters_that_name_no_folder_refuse_the_base_alone() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    vault.put(
        "memory/reading.base",
        "filters: state == \"next\"\nviews:\n- type: table\n  name: All\n  order: [id]\n",
    )?;
    let server = vault.server()?;

    assert_eq!(
        refused(&server, "base_record_create", book("next")).await?,
        "records/no-folder"
    );
    assert_eq!(
        refused(&server, "base_query", json!({"path": "memory/reading.base"})).await?,
        "records/no-folder"
    );
    ok(&server, "fs_write_file", json!({"path": NEW, "content": "A note.\n"})).await?;
    assert!(vault.path(NEW).exists());
    Ok(())
}

#[tokio::test]
async fn the_events_base_cannot_keep_its_records_in_a_database() -> Result<(), BoxError> {
    let vault = RecordVault::empty()?;
    vault.put("templates/reading.md", TEMPLATE)?;
    vault.put(
        "memory/events.base",
        &READING_BASE.replace("memory/reading", "memory/events"),
    )?;
    vault.put("memory/events.md", &sidecar(0, &format!("{SQLITE}event_kinds: []\n")))?;
    let server = vault.server()?;

    let mut event = book("next");
    event["path"] = json!("memory/events.base");
    assert_eq!(
        refused(&server, "base_record_create", event).await?,
        "records/events-unsupported"
    );
    assert!(!vault.database().exists());
    Ok(())
}

#[tokio::test]
async fn two_bases_of_records_cannot_share_a_folder() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    vault.put("memory/again.base", READING_BASE)?;
    vault.put("memory/again.md", &sidecar(0, SQLITE))?;

    assert_folder_refused(&vault, "records/folder-shared").await
}

#[tokio::test]
async fn indexes_sidecars_and_narrower_bases_are_not_records_of_a_wider_one() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    vault.put(
        "memory/reading/shelf.base",
        "filters: file.inFolder(\"memory/reading/shelf\")\n",
    )?;
    vault.put("memory/reading/shelf.md", &sidecar(0, SQLITE))?;
    let server = destructive(&vault)?;

    let mut narrow = book("next");
    narrow["path"] = json!("memory/reading/shelf.base");
    let shelved = ok(&server, "base_record_create", narrow).await?;
    let wide = ok(&server, "base_record_create", book("next")).await?;

    assert_eq!(shelved["path"], json!("memory/reading/shelf/book-001.md"));
    assert_eq!(wide["path"], json!("memory/reading/book-001.md"));
    assert_eq!(vault.register()?.len(), 2);
    let sidecar_read = ok(&server, "fs_read_text_file", json!({"path": "memory/reading/shelf.md"})).await?;
    assert!(
        sidecar_read["content"]
            .as_str()
            .is_some_and(|text| text.contains("base_id"))
    );
    assert!(vault.path("memory/reading/shelf.md").exists());
    let mut outside = book("next");
    outside["folder"] = json!("shelf");
    assert_eq!(
        refused(&server, "base_record_create", outside).await?,
        "records/outside-scope"
    );
    // A folder holding records is as undeletable through the tools as a folder holding notes.
    assert_eq!(
        refused(
            &server,
            "fs_delete_file",
            json!({"path": "memory/reading", "hard": true})
        )
        .await?,
        "io/directory-not-empty"
    );
    Ok(())
}

#[tokio::test]
async fn a_folder_of_records_moves_with_them_and_empties_record_by_record() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = destructive(&vault)?;
    let mut shelved = book("next");
    shelved["folder"] = json!("old");
    ok(&server, "base_record_create", shelved).await?;

    ok(
        &server,
        "fs_move_file",
        json!({"source": "memory/reading/old", "destination": "memory/reading/new"}),
    )
    .await?;
    let moved = "memory/reading/new/book-001.md";
    ok(&server, "fs_read_text_file", json!({"path": moved})).await?;
    assert_eq!(
        refused(
            &server,
            "fs_delete_file",
            json!({"path": "memory/reading/new", "hard": true})
        )
        .await?,
        "io/directory-not-empty"
    );
    ok(&server, "fs_delete_file", json!({"path": moved, "hard": true})).await?;
    assert_eq!(
        refused(&server, "fs_read_text_file", json!({"path": moved})).await?,
        "path/not-found"
    );
    Ok(())
}

#[tokio::test]
async fn a_base_of_notes_beside_a_base_of_records_works_as_before() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    vault.put(
        "memory/films.base",
        &READING_BASE.replace("memory/reading", "memory/films"),
    )?;
    vault.put("memory/films.md", &sidecar(4, ""))?;
    let server = vault.server()?;
    let mut film = book("next");
    film["path"] = json!("memory/films.base");

    let created = ok(&server, "base_record_create", film).await?;

    assert_eq!(created["key"], json!("BOOK-005"));
    assert!(vault.path("memory/films/book-005.md").exists());
    assert!(vault.file("memory/films.md")?.contains("BOOK: 5"));
    assert!(!vault.database().exists());
    Ok(())
}

#[tokio::test]
async fn a_folder_changed_while_the_database_is_locked_is_refused_once_it_can_be_read() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = vault.server()?;
    ok(&server, "base_record_create", book("next")).await?;
    let holder = rusqlite::Connection::open(vault.database())?;
    holder.execute_batch("BEGIN EXCLUSIVE")?;
    let changed = vault
        .file("memory/reading.base")?
        .replace("memory/reading", "memory/elsewhere");
    vault.put("memory/reading.base", &changed)?;
    assert_eq!(
        refused(&server, "base_record_create", book("next")).await?,
        "records/database-busy"
    );
    drop(holder);

    assert_eq!(
        refused(&server, "base_record_create", book("next")).await?,
        "records/folder-changed"
    );
    Ok(())
}
