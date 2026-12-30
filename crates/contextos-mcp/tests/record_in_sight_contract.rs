//! Good records are never hidden, dropped, or misplaced: not by moving a base, not by rebuilding a damaged database,
//! and not by a part of the database or of the vault that cannot be read.

mod support;

use contextos_mcp::ContextOsServer;
use contextos_records::{Access, VaultDatabase};
use serde_json::{Value, json};
use support::record_lost::{BASE, FIRST, SECOND, books, findings, rebuild, rebuilt, text};
use support::record_notes::{NOTES, WITHOUT_NOTES, read, redeclare, server};
use support::record_vault::{BoxError, READING_BASE, RecordVault, SQLITE, TEMPLATE, book, note, ok, refused, sidecar};

/// The records folder the database registers for the base at `base`.
fn registered_folder(vault: &RecordVault, base: &str) -> Result<String, BoxError> {
    VaultDatabase::open(vault.sqlite.path(), Access::Look)?
        .registered()?
        .into_iter()
        .find(|row| row.location.path == base)
        .map(|row| row.location.folder)
        .ok_or_else(|| format!("{base} is not registered").into())
}

/// Points the reading base's filters at another folder than the one that holds its records.
fn refolder(vault: &RecordVault) -> Result<(), BoxError> {
    let held = vault.file(BASE)?;
    vault.put(BASE, &held.replace("memory/reading", "memory/library"))
}

/// The number of the records table of the base at `base`.
fn number(vault: &RecordVault, base: &str) -> Result<i64, BoxError> {
    let database = rusqlite::Connection::open(vault.database())?;
    Ok(database.query_row("SELECT id FROM bases WHERE path = ?", [base], |row| row.get(0))?)
}

/// Overwrites the first page of the table or index `name`, leaving the rest of the database as it was.
fn damage_page(vault: &RecordVault, name: &str) -> Result<(), BoxError> {
    let database = rusqlite::Connection::open(vault.database())?;
    let root: i64 = database.query_row("SELECT rootpage FROM sqlite_master WHERE name = ?", [name], |row| {
        row.get(0)
    })?;
    let size: i64 = database.pragma_query_value(None, "page_size", |row| row.get(0))?;
    drop(database);
    let (root, size) = (usize::try_from(root)?, usize::try_from(size)?);
    let mut bytes = std::fs::read(vault.database())?;
    bytes
        .get_mut((root - 1) * size..root * size)
        .ok_or("the page is not in the file")?
        .fill(0xFF);
    Ok(std::fs::write(vault.database(), bytes)?)
}

async fn move_base(server: &ContextOsServer, from: &str, to: &str) -> Result<Value, BoxError> {
    ok(server, "fs_move_file", json!({"source": from, "destination": to})).await
}

#[tokio::test]
async fn a_base_moved_while_refused_still_knows_where_its_records_are() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let server = server(&vault)?;
    refolder(&vault)?;
    vault.put("templates/reading.md", "---\ntype: book\n---\n")?;

    move_base(&server, BASE, "memory/books.base").await?;
    assert_eq!(registered_folder(&vault, "memory/books.base")?, "memory/reading");
    vault.put("templates/reading.md", TEMPLATE)?;

    let moved = json!({"path": "memory/books.base"});
    assert_eq!(refused(&server, "base_query", moved).await?, "records/folder-changed");
    assert_eq!(
        refused(
            &server,
            "fs_write_file",
            json!({"path": FIRST, "content": note("BOOK-001", "a")})
        )
        .await?,
        "records/folder-changed"
    );
    // Put back, the filters name the folder the records were in all along.
    let held = vault.file("memory/books.base")?;
    vault.put("memory/books.base", &held.replace("memory/library", "memory/reading"))?;
    ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
    Ok(())
}

#[tokio::test]
async fn a_copy_that_follows_its_notes_to_another_folder_is_registered_there() -> Result<(), BoxError> {
    let vault = RecordVault::declared("secondary: sqlite\ntemplate: '[[templates/reading]]'\n")?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", book("next")).await?;
    assert_eq!(registered_folder(&vault, BASE)?, "memory/reading");

    vault.rename("memory/reading", "memory/library")?;
    refolder(&vault)?;
    let written = json!({"path": "memory/library/book-002.md", "content": note("BOOK-002", "next")});
    ok(&server, "fs_write_file", written).await?;

    assert_eq!(registered_folder(&vault, BASE)?, "memory/library");
    Ok(())
}

#[tokio::test]
async fn a_base_promoted_after_moving_folder_is_registered_where_its_records_are() -> Result<(), BoxError> {
    let vault = RecordVault::declared("secondary: sqlite\ntemplate: '[[templates/reading]]'\n")?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", book("next")).await?;

    vault.rename("memory/reading", "memory/library")?;
    refolder(&vault)?;
    redeclare(&vault, "secondary: sqlite", "primary: sqlite")?;
    // A server's start promotes the base, with no write to follow.
    drop(server);
    let _started = vault.server()?;

    assert_eq!(registered_folder(&vault, BASE)?, "memory/library");
    Ok(())
}

#[tokio::test]
async fn a_changed_folder_is_refused_when_the_record_paths_cannot_be_read() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let server = server(&vault)?;
    refolder(&vault)?;
    let index = format!("records_{}_path_exact", number(&vault, BASE)?);
    damage_page(&vault, &index)?;

    for (tool, arguments) in [
        ("base_query", json!({"path": BASE})),
        ("base_record_create", book("next")),
    ] {
        assert_eq!(
            refused(&server, tool, arguments).await?,
            "records/database-damaged",
            "{tool}"
        );
    }
    assert_eq!(registered_folder(&vault, BASE)?, "memory/reading");
    Ok(())
}

const GAMES: &str = "memory/games.base";

/// Declares a second base of records, over its own folder.
fn declare_games(vault: &RecordVault) -> Result<(), BoxError> {
    vault.put(GAMES, "filters: file.inFolder(\"memory/games\")\n")?;
    vault.put(
        "memory/games.md",
        &sidecar(0, SQLITE).replace("reading.base|reading", "games.base|games"),
    )
}

fn game() -> Value {
    let mut request = book("next");
    request["path"] = json!(GAMES);
    request
}

#[tokio::test]
async fn a_new_base_over_a_gone_bases_folder_is_refused_though_its_path_holds_a_renamed_bases_row()
-> Result<(), BoxError> {
    // Whether or not the two name the folder's subfolders alike, it is the same folder.
    for folder in ["file.inFolder(\"memory/games\")", "file.folder == \"memory/games\""] {
        let vault = books(WITHOUT_NOTES).await?;
        declare_games(&vault)?;
        let server = server(&vault)?;
        ok(&server, "base_record_create", game()).await?;

        std::fs::remove_file(vault.path(GAMES))?;
        std::fs::remove_file(vault.path("memory/games.md"))?;
        vault.rename(BASE, "memory/books.base")?;
        vault.rename("memory/reading.md", "memory/books.md")?;
        vault.put(BASE, &READING_BASE.replace("file.inFolder(\"memory/reading\")", folder))?;
        vault.put("memory/reading.md", &sidecar(0, WITHOUT_NOTES))?;

        for (tool, arguments) in [
            ("base_query", json!({"path": BASE})),
            ("base_record_create", book("next")),
        ] {
            assert_eq!(
                refused(&server, tool, arguments).await?,
                "records/base-unnamed",
                "{folder} {tool}"
            );
        }
        // The renamed base is untouched.
        ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
    }
    Ok(())
}

/// The reading base declared with notes, then without, so that its notes are older than its records, beside a games
/// base whose table is then damaged.
async fn damaged_beside_newer_records() -> Result<RecordVault, BoxError> {
    let vault = books(NOTES).await?;
    declare_games(&vault)?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", game()).await?;
    redeclare(&vault, "secondary: notes", "secondary: none")?;
    ok(
        &server,
        "frontmatter_update",
        json!({"path": FIRST, "patch": {"state": "done"}}),
    )
    .await?;
    damage_page(&vault, &format!("records_{}", number(&vault, GAMES)?))?;
    Ok(vault)
}

/// The message of the finding about the base at `base`.
async fn finding_about(server: &ContextOsServer, base: &str) -> Result<String, BoxError> {
    findings(server)
        .await?
        .iter()
        .map(|finding| text(finding, "message"))
        .find(|message| message.contains(base))
        .map(str::to_owned)
        .ok_or_else(|| format!("no finding about {base}").into())
}

#[tokio::test]
async fn rebuilding_a_damaged_database_carries_the_named_base_when_it_can_all_be_read() -> Result<(), BoxError> {
    let vault = damaged_beside_newer_records().await?;
    let server = server(&vault)?;
    let held = [read(&server, FIRST).await?, read(&server, SECOND).await?];
    let id = vault.base_id("memory/reading.md")?;

    let whole = finding_about(&server, BASE).await?;
    assert!(whole.contains("can still be read"), "{whole}");
    let damaged = finding_about(&server, GAMES).await?;
    assert!(!damaged.contains("can still be read"), "{damaged}");

    let preview = rebuild(&server, true).await?;
    let preview = text(&preview[0], "message");
    assert!(
        preview.contains("would rebuild") && preview.contains("as they are"),
        "{preview}"
    );
    assert!(
        preview.contains("cannot be carried") && preview.contains(GAMES),
        "{preview}"
    );

    let (resolved, message) = rebuilt(&server).await?;

    assert!(resolved, "{message}");
    assert!(message.contains("as they were"), "{message}");
    assert_eq!([read(&server, FIRST).await?, read(&server, SECOND).await?], held);
    assert!(held[0].contains("done"), "{}", held[0]);
    assert_eq!(vault.base_id("memory/reading.md")?, id);
    assert_eq!(
        ok(&server, "base_record_create", book("next")).await?["key"],
        json!("BOOK-003")
    );
    Ok(())
}

#[tokio::test]
async fn a_base_that_can_all_be_read_is_carried_with_no_note_to_rebuild_from() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    declare_games(&vault)?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", game()).await?;
    damage_page(&vault, &format!("records_{}", number(&vault, GAMES)?))?;

    let (resolved, message) = rebuilt(&server).await?;

    assert!(resolved, "{message}");
    read(&server, FIRST).await?;
    read(&server, SECOND).await?;
    Ok(())
}

#[tokio::test]
async fn a_healthy_base_registered_at_the_named_bases_path_is_kept_by_a_rebuild() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    declare_games(&vault)?;
    // One server throughout, so that no start-up work registers the new base before the rebuild does.
    let server = server(&vault)?;
    ok(&server, "base_record_create", game()).await?;
    // The reading base is renamed outside the server, and another is made under its old name.
    vault.rename(BASE, "memory/books.base")?;
    vault.rename("memory/reading.md", "memory/books.md")?;
    vault.put(BASE, &READING_BASE.replace("memory/reading", "memory/fresh"))?;
    vault.put("memory/reading.md", &sidecar(0, NOTES))?;
    vault.put("memory/fresh/book-001.md", &note("BOOK-001", "new"))?;
    damage_page(&vault, &format!("records_{}", number(&vault, GAMES)?))?;
    let held = read(&server, FIRST).await?;

    let preview = rebuild(&server, true).await?;
    let preview = text(&preview[0], "message");
    assert!(preview.contains("memory/books.base"), "{preview}");

    let (resolved, message) = rebuilt(&server).await?;

    assert!(resolved, "{message}");
    assert!(message.contains("memory/books.base"), "{message}");
    assert_eq!(read(&server, FIRST).await?, held);
    read(&server, SECOND).await?;
    read(&server, "memory/fresh/book-001.md").await?;
    let paths: Vec<String> = vault.register()?.into_iter().map(|row| row.path).collect();
    assert_eq!(paths, ["memory/books.base", BASE]);
    Ok(())
}

#[tokio::test]
async fn records_no_base_holds_at_the_named_bases_path_are_set_aside_by_a_rebuild() -> Result<(), BoxError> {
    let vault = books(NOTES).await?;
    declare_games(&vault)?;
    let first = server(&vault)?;
    ok(&first, "base_record_create", game()).await?;
    drop(first);
    let id = vault.base_id("memory/reading.md")?;
    let other = "0".repeat(32);
    let sidecar = vault.file("memory/reading.md")?.replace(&id, &other);
    vault.put("memory/reading.md", &sidecar)?;
    damage_page(&vault, &format!("records_{}", number(&vault, GAMES)?))?;
    let server = server(&vault)?;

    let (resolved, message) = rebuilt(&server).await?;

    assert!(resolved, "{message}");
    assert!(message.contains(&id), "{message}");
    let kept = vault.register()?;
    assert!(kept.iter().any(|row| row.id == id && row.holds_records), "{kept:?}");
    Ok(())
}

/// Sets the permissions of the folder or file at `relative`, returning whether it can then be read.
#[cfg(unix)]
fn permit(vault: &RecordVault, relative: &str, mode: u32) -> Result<bool, BoxError> {
    use std::os::unix::fs::PermissionsExt;
    let path = vault.path(relative);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
    Ok(if path.is_dir() {
        std::fs::read_dir(path).is_ok()
    } else {
        std::fs::File::open(path).is_ok()
    })
}

#[cfg(unix)]
#[tokio::test]
async fn no_database_is_started_while_what_may_show_one_was_lost_cannot_be_read() -> Result<(), BoxError> {
    // The folder that holds the other base's sidecar, and the sidecar alone.
    for (closed, open) in [("hidden", 0o755), ("hidden/games.md", 0o644)] {
        refuses_a_new_database(closed, open).await?;
    }
    Ok(())
}

#[cfg(unix)]
async fn refuses_a_new_database(closed: &str, open: u32) -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    vault.put("hidden/games.base", "filters: file.inFolder(\"hidden/games\")\n")?;
    vault.put(
        "hidden/games.md",
        &sidecar(0, SQLITE).replace("reading.base|reading", "games.base|games"),
    )?;
    let server = server(&vault)?;
    let mut request = book("next");
    request["path"] = json!("hidden/games.base");
    ok(&server, "base_record_create", request).await?;
    std::fs::remove_file(vault.database())?;
    // A process that may list any folder, such as root's, cannot be kept out, and there is nothing to show.
    if permit(&vault, closed, 0o000)? {
        permit(&vault, closed, open)?;
        return Ok(());
    }

    let server = self::server(&vault)?;
    let result = support::record_vault::call(&server, "base_record_create", book("next")).await;
    permit(&vault, closed, open)?;

    let body = result?.structured_content.unwrap_or_default();
    assert_eq!(text(&body, "code"), "records/database-missing", "{body}");
    assert!(text(&body, "message").contains(closed), "{body}");
    assert!(!vault.database().exists(), "a database was started");
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn a_folder_that_cannot_be_listed_does_not_stop_a_vault_being_served() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    vault.put("hidden/note.md", "# Hidden\n")?;
    if permit(&vault, "hidden", 0o000)? {
        permit(&vault, "hidden", 0o755)?;
        return Ok(());
    }

    let server = server(&vault)?;
    let read = support::record_vault::call(&server, "fs_read_text_file", json!({"path": FIRST})).await;
    let created = support::record_vault::call(&server, "base_record_create", book("next")).await;
    permit(&vault, "hidden", 0o755)?;

    assert_eq!(read?.is_error, Some(false));
    assert_eq!(created?.is_error, Some(false));
    Ok(())
}
