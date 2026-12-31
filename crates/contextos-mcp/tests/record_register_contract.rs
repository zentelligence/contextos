//! One database holds every SQLite base of a vault, and its register says which base each set of records belongs to:
//! bases do not affect each other, a lost database is never replaced by another, and nothing that may be deleted holds
//! any part of a record.

mod support;

use contextos_mcp::ContextOsServer;
use contextos_records::BaseRole;
use serde_json::{Value, json};
use support::record_lost::{FIRST, finding, findings, rebuild, rebuilt, resolve, text};
use support::record_vault::{BoxError, RecordVault, SQLITE, book, ok, refused, sidecar};

const READING: &str = "memory/reading.base";
const GAMES: &str = "memory/games.base";
const GAME: &str = "memory/games/book-001.md";

/// Declares a second base of records, over its own folder.
fn declare_games(vault: &RecordVault) -> Result<(), BoxError> {
    vault.put(GAMES, "filters: file.inFolder(\"memory/games\")\n")?;
    vault.put(
        "memory/games.md",
        &sidecar(0, SQLITE).replace("reading.base|reading", "games.base|games"),
    )
}

fn game(state: &str) -> Value {
    let mut request = book(state);
    request["path"] = json!(GAMES);
    request
}

/// Both bases, each with one record, with the server that wrote them.
async fn two_bases() -> Result<(RecordVault, ContextOsServer), BoxError> {
    let vault = RecordVault::sqlite()?;
    declare_games(&vault)?;
    let server = vault.server()?;
    ok(&server, "base_record_create", book("next")).await?;
    ok(&server, "base_record_create", game("next")).await?;
    Ok((vault, server))
}

async fn content(server: &ContextOsServer, path: &str) -> Result<String, BoxError> {
    let read = ok(server, "fs_read_text_file", json!({"path": path})).await?;
    Ok(read["content"].as_str().unwrap_or_default().to_owned())
}

#[tokio::test]
async fn two_bases_in_one_database_do_not_affect_each_other() -> Result<(), BoxError> {
    let (vault, server) = two_bases().await?;
    assert_eq!(vault.register()?.len(), 2);
    let games = content(&server, GAME).await?;

    ok(&server, "base_record_create", book("next")).await?;
    ok(
        &server,
        "frontmatter_update",
        json!({"path": FIRST, "patch": {"state": "done"}}),
    )
    .await?;
    for path in [FIRST, "memory/reading/book-002.md"] {
        ok(&server, "fs_delete_file", json!({"path": path})).await?;
    }

    assert_eq!(content(&server, GAME).await?, games);
    let view = ok(&server, "base_query", json!({"path": GAMES, "ids": ["BOOK-001"]})).await?;
    assert_eq!(view["records"].as_array().map(Vec::len), Some(1), "{view}");
    assert_eq!(
        ok(&server, "base_record_create", game("next")).await?["key"],
        json!("BOOK-002")
    );
    assert_eq!(
        ok(&server, "base_record_create", book("next")).await?["key"],
        json!("BOOK-003")
    );
    Ok(())
}

#[tokio::test]
async fn an_older_backup_without_one_base_refuses_that_base_and_serves_the_others() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = vault.server()?;
    ok(&server, "base_record_create", book("next")).await?;
    let backup = std::fs::read(vault.database())?;
    declare_games(&vault)?;
    ok(&server, "base_record_create", game("next")).await?;
    drop(server);
    std::fs::write(vault.database(), backup)?;

    let server = vault.server()?;

    for (tool, arguments) in [
        ("fs_read_text_file", json!({"path": GAME})),
        ("base_record_create", game("next")),
        ("fs_list_directory", json!({"path": "memory/games"})),
    ] {
        assert_eq!(
            refused(&server, tool, arguments).await?,
            "records/base-missing",
            "{tool}"
        );
    }
    content(&server, FIRST).await?;
    ok(&server, "base_record_create", book("next")).await?;
    let found = finding(&server, "record_database_missing").await?;
    assert!(text(&found, "message").contains(GAMES), "{found}");
    assert_eq!(vault.register()?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn no_base_may_start_a_database_in_the_place_of_a_lost_one() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = vault.server()?;
    ok(&server, "base_record_create", book("next")).await?;
    let server = vault.lose_under(server, RecordVault::server)?;
    // A base that has never had records, one that keeps a copy, and the same asked of a server just started.
    declare_games(&vault)?;
    vault.put("memory/films.base", "filters: file.inFolder(\"memory/films\")\n")?;
    let copied = "secondary: sqlite\ntemplate: '[[templates/reading]]'\n";
    vault.put(
        "memory/films.md",
        &sidecar(0, copied).replace("reading.base|reading", "films.base|films"),
    )?;

    for server in [server, vault.server()?] {
        assert_eq!(
            refused(&server, "base_record_create", game("next")).await?,
            "records/database-missing"
        );
        let mut film = book("next");
        film["path"] = json!("memory/films.base");
        let made = support::record_vault::call(&server, "base_record_create", film).await?;
        assert_eq!(made.is_error, Some(false), "a base of notes is served: {made:?}");
        let warned = made.structured_content.unwrap_or_default().to_string();
        assert!(warned.contains("records/copy-failed"), "{warned}");
    }
    assert!(!vault.database().exists());
    Ok(())
}

#[tokio::test]
async fn a_database_is_not_started_for_a_new_base_when_only_a_stranded_sidecar_shows_one_was_lost()
-> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = vault.server()?;
    ok(&server, "base_record_create", book("next")).await?;
    drop(vault.lose_under(server, RecordVault::server)?);
    vault.rename(READING, "memory/books.unused")?;
    declare_games(&vault)?;

    assert_eq!(
        refused(&vault.server()?, "base_record_create", game("next")).await?,
        "records/database-missing"
    );
    assert!(!vault.database().exists());
    Ok(())
}

#[tokio::test]
async fn deleting_the_whole_state_directory_leaves_every_record_readable() -> Result<(), BoxError> {
    let (vault, server) = two_bases().await?;
    let held = [content(&server, FIRST).await?, content(&server, GAME).await?];
    drop(server);

    std::fs::remove_dir_all(vault.state.path())?;
    let server = vault.server()?;

    assert_eq!([content(&server, FIRST).await?, content(&server, GAME).await?], held);
    assert_eq!(
        ok(&server, "base_record_create", book("next")).await?["key"],
        json!("BOOK-002")
    );
    assert!(!vault.state.path().join("bases.sqlite").exists());
    Ok(())
}

/// Overwrites the first page of the records table of the base at `base`, leaving every shared table as it was.
fn damage_records_of(vault: &RecordVault, base: &str) -> Result<(), BoxError> {
    let connection = rusqlite::Connection::open(vault.database())?;
    let number: i64 = connection.query_row("SELECT id FROM bases WHERE path = ?", [base], |row| row.get(0))?;
    let page: u32 = connection.query_row(
        "SELECT rootpage FROM sqlite_master WHERE name = ?",
        [format!("records_{number}")],
        |row| row.get(0),
    )?;
    let size: u32 = connection.pragma_query_value(None, "page_size", |row| row.get(0))?;
    drop(connection);
    let mut bytes = std::fs::read(vault.database())?;
    let size = usize::try_from(size)?;
    let start = usize::try_from(page - 1)? * size;
    bytes
        .get_mut(start..start + size)
        .ok_or("the page lies outside the file")?
        .fill(0xFF);
    Ok(std::fs::write(vault.database(), bytes)?)
}

#[tokio::test]
async fn a_rebuild_of_a_damaged_database_carries_the_other_base_across() -> Result<(), BoxError> {
    let vault = RecordVault::declared("primary: sqlite\nsecondary: notes\ntemplate: '[[templates/reading]]'\n")?;
    declare_games(&vault)?;
    let server = vault.server()?;
    ok(&server, "base_record_create", book("next")).await?;
    ok(&server, "base_record_create", game("next")).await?;
    // The games have no notes, so only carrying them across can keep them.
    let games = content(&server, GAME).await?;
    let id = vault.base_id("memory/games.md")?;
    damage_records_of(&vault, READING)?;

    let preview = rebuild(&server, true).await?;
    let message = text(&preview[0], "message");
    assert!(
        message.contains("carried across") && message.contains(GAMES),
        "{message}"
    );
    let (resolved, message) = rebuilt(&server).await?;

    assert!(resolved, "{message}");
    assert!(
        message.contains("carried across") && message.contains(GAMES),
        "{message}"
    );
    content(&server, FIRST).await?;
    assert_eq!(content(&server, GAME).await?, games);
    let register = vault.register()?;
    let rows: Vec<(&str, BaseRole)> = register.iter().map(|row| (row.path.as_str(), row.role)).collect();
    assert_eq!(rows, [(GAMES, BaseRole::Primary), (READING, BaseRole::Primary)]);
    assert_eq!(register[0].id, id);
    assert_eq!(
        ok(&server, "base_record_create", game("next")).await?["key"],
        json!("BOOK-002")
    );
    Ok(())
}

#[tokio::test]
async fn a_rebuild_names_the_base_it_cannot_carry_and_leaves_it_refused() -> Result<(), BoxError> {
    let vault = RecordVault::declared("primary: sqlite\nsecondary: notes\ntemplate: '[[templates/reading]]'\n")?;
    declare_games(&vault)?;
    let server = vault.server()?;
    ok(&server, "base_record_create", book("next")).await?;
    ok(&server, "base_record_create", game("next")).await?;
    damage_records_of(&vault, GAMES)?;
    let listed = findings(&server).await?;
    assert_eq!(listed.len(), 2, "every base in the file is affected: {listed:?}");

    let preview = rebuild(&server, true).await?;
    let message = text(&preview[0], "message");
    assert!(
        message.contains("cannot be carried") && message.contains(GAMES),
        "{message}"
    );
    let (resolved, message) = rebuilt(&server).await?;

    assert!(resolved, "{message}");
    assert!(message.contains("left refused") && message.contains(GAMES), "{message}");
    content(&server, FIRST).await?;
    assert_eq!(
        refused(&server, "base_record_create", game("next")).await?,
        "records/base-missing"
    );
    Ok(())
}

#[tokio::test]
async fn a_base_the_sound_database_lacks_is_added_from_its_notes_and_nothing_else_changes() -> Result<(), BoxError> {
    let vault = RecordVault::declared("primary: sqlite\nsecondary: notes\ntemplate: '[[templates/reading]]'\n")?;
    declare_games(&vault)?;
    let server = vault.server()?;
    ok(&server, "base_record_create", game("next")).await?;
    let games = content(&server, GAME).await?;
    let backup = std::fs::read(vault.database())?;
    ok(&server, "base_record_create", book("next")).await?;
    drop(server);
    std::fs::write(vault.database(), backup)?;
    let server = vault.server()?;
    assert_eq!(
        refused(&server, "fs_read_text_file", json!({"path": FIRST})).await?,
        "records/base-missing"
    );

    let outcomes = resolve(&server, json!({"path": READING})).await?;

    assert_eq!(outcomes[0]["resolved"], json!(true), "{outcomes:?}");
    content(&server, FIRST).await?;
    assert_eq!(content(&server, GAME).await?, games);
    assert_eq!(vault.register()?.len(), 2);
    assert_eq!(
        std::fs::read_dir(vault.sqlite.path())?.count(),
        1,
        "nothing was set aside"
    );
    Ok(())
}

/// The row belongs to a base that is still there, whose sidecar has lost its id, so it is not left behind by one that
/// has gone and a view of notes over the folder is not refused for it.
#[tokio::test]
async fn a_view_of_notes_is_not_refused_for_a_row_whose_base_is_still_there() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    ok(&vault.server()?, "base_record_create", book("next")).await?;
    vault.put("memory/reading.md", &sidecar(0, SQLITE))?;
    vault.put("memory/view.base", &vault.file(READING)?)?;
    let server = vault.server()?;

    ok(&server, "base_query", json!({"path": "memory/view.base"})).await?;
    Ok(())
}

/// Taking `primary` out of a copy's sidecar does not make its id any less another base's.
#[tokio::test]
async fn a_copy_of_a_base_declared_as_notes_is_refused() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    ok(&vault.server()?, "base_record_create", book("next")).await?;
    let held = vault.file("memory/reading.md")?.replace(SQLITE, "");
    vault.put("memory/copy.md", &held)?;
    vault.put("memory/copy.base", &vault.file(READING)?)?;
    let server = vault.server()?;
    let mut request = book("next");
    request["path"] = json!("memory/copy.base");

    let code = refused(&server, "base_record_create", request).await?;

    assert_eq!(code, "records/base-copied");
    Ok(())
}
