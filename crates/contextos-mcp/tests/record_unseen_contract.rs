//! A base is never taken for gone because it cannot be looked at, and a new base over the folder of one that has gone
//! is refused whenever the records of either could lie in the other's.

mod support;

#[cfg(unix)]
use contextos_mcp::ContextOsServer;
use serde_json::{Value, json};
use support::record_lost::{findings, text};
use support::record_notes::server;
use support::record_vault::{BoxError, RecordVault, SQLITE, TEMPLATE, book, call, note, ok, refused, sidecar};
#[cfg(unix)]
use support::{record_notes::WITHOUT_NOTES, record_vault::READING_BASE};

#[cfg(unix)]
const SHELVED: &str = "shelf/reading.base";
#[cfg(unix)]
const FIRST: &str = "memory/reading/book-001.md";

/// The reading base kept in a folder of its own, away from its records, holding one book.
#[cfg(unix)]
async fn shelved() -> Result<RecordVault, BoxError> {
    let vault = RecordVault::empty()?;
    vault.put("templates/reading.md", TEMPLATE)?;
    vault.put(SHELVED, READING_BASE)?;
    vault.put("shelf/reading.md", &sidecar(0, WITHOUT_NOTES))?;
    let mut request = book("next");
    request["path"] = json!(SHELVED);
    ok(&server(&vault)?, "base_record_create", request).await?;
    Ok(vault)
}

/// Closes the shelf to `mode`, returning whether that keeps this process out, which it cannot keep root.
#[cfg(unix)]
fn close(vault: &RecordVault, mode: u32) -> Result<bool, BoxError> {
    use std::os::unix::fs::PermissionsExt;
    let shelf = vault.path("shelf");
    std::fs::set_permissions(&shelf, std::fs::Permissions::from_mode(mode))?;
    Ok(std::fs::read_dir(&shelf).is_err() || std::fs::metadata(shelf.join("reading.base")).is_err())
}

#[cfg(unix)]
fn open(vault: &RecordVault) -> Result<(), BoxError> {
    close(vault, 0o755).map(|_| ())
}

/// What a read, a write, and a read of the folder say of the shelved base's record while the shelf is closed.
#[cfg(unix)]
async fn refusals(server: &ContextOsServer) -> Vec<String> {
    let mut codes = Vec::new();
    for (tool, arguments) in [
        ("fs_read_text_file", json!({"path": FIRST})),
        (
            "fs_write_file",
            json!({"path": FIRST, "content": note("BOOK-001", "a")}),
        ),
        ("fs_list_directory", json!({"path": "memory/reading"})),
    ] {
        codes.push(match call(server, tool, arguments).await {
            Ok(result) => {
                let body = result.structured_content.unwrap_or(Value::Null);
                body["code"]
                    .as_str()
                    .map_or_else(|| format!("{tool}: {body}"), str::to_owned)
            }
            Err(error) => error.to_string(),
        });
    }
    codes
}

#[cfg(unix)]
#[tokio::test]
async fn a_base_whose_folder_cannot_be_entered_is_refused_and_not_forgotten() -> Result<(), BoxError> {
    // Neither entered nor listed, and listed but not entered; by a server that had seen the base and by one that
    // had not.
    for mode in [0o000, 0o444] {
        for seen in [false, true] {
            let vault = shelved().await?;
            let running = server(&vault)?;
            if seen {
                ok(&running, "fs_read_text_file", json!({"path": FIRST})).await?;
            }
            if !close(&vault, mode)? {
                return open(&vault);
            }
            let codes = refusals(&running).await;
            open(&vault)?;

            assert_eq!(codes, ["records/invalid-declaration"; 3], "{mode:o} seen={seen}");
            assert!(!vault.path(FIRST).exists(), "{mode:o} seen={seen}: a note was written");
            // Opened again, the base is served as before.
            ok(&running, "fs_read_text_file", json!({"path": FIRST})).await?;
        }
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn a_base_whose_folder_cannot_be_listed_is_still_known_to_a_server_that_starts_then() -> Result<(), BoxError> {
    let vault = shelved().await?;
    if !close(&vault, 0o111)? {
        return open(&vault);
    }
    let started = server(&vault);
    let read = match &started {
        Ok(server) => call(server, "fs_read_text_file", json!({"path": FIRST})).await,
        Err(error) => Err(error.to_string().into()),
    };
    open(&vault)?;

    let result = read?;
    assert_eq!(result.is_error, Some(false), "{result:?}");
    Ok(())
}

fn over(filters: &str) -> String {
    format!("filters: {filters}\nviews:\n- type: table\n  name: All\n  order: [file.path]\n")
}

/// Declares a base of records at `path` with `filters`, over a sidecar holding no id.
fn declare(vault: &RecordVault, name: &str, filters: &str) -> Result<(), BoxError> {
    vault.put(&format!("memory/{name}.base"), &over(filters))?;
    vault.put(
        &format!("memory/{name}.md"),
        &sidecar(0, SQLITE).replace("reading.base|reading", &format!("{name}.base|{name}")),
    )
}

fn entry(name: &str) -> Value {
    let mut request = book("next");
    request["path"] = json!(format!("memory/{name}.base"));
    request
}

fn remove(vault: &RecordVault, name: &str) -> Result<(), BoxError> {
    std::fs::remove_file(vault.path(&format!("memory/{name}.base")))?;
    Ok(std::fs::remove_file(vault.path(&format!("memory/{name}.md")))?)
}

/// A vault in which the games base, declared with `filters` and holding a record, has gone.
async fn games_gone(filters: &str) -> Result<RecordVault, BoxError> {
    let vault = RecordVault::empty()?;
    vault.put("templates/reading.md", TEMPLATE)?;
    declare(&vault, "games", filters)?;
    ok(&server(&vault)?, "base_record_create", entry("games")).await?;
    remove(&vault, "games")?;
    Ok(vault)
}

/// The code a create in a new base declared with `filters` is refused with, or `None` when it is accepted.
async fn create_over(vault: &RecordVault, filters: &str) -> Result<Option<String>, BoxError> {
    declare(vault, "fresh", filters)?;
    let result = call(&server(vault)?, "base_record_create", entry("fresh")).await?;
    let body = result.structured_content.unwrap_or(Value::Null);
    if std::env::var_os("SHOW").is_some() {
        eprintln!("{filters}: {body}");
    }
    Ok((result.is_error == Some(true)).then(|| body["code"].as_str().unwrap_or_default().to_owned()))
}

#[tokio::test]
async fn a_new_base_is_refused_where_its_folder_and_a_gone_bases_could_share_records() -> Result<(), BoxError> {
    for (gone, new) in [
        // The new folder holds the gone one.
        ("file.inFolder(\"memory/area/games\")", "file.inFolder(\"memory/area\")"),
        // The new folder lies in the gone one.
        (
            "file.inFolder(\"memory/area/games\")",
            "file.folder == \"memory/area/games/old\"",
        ),
        // The two differ only in case.
        (
            "file.inFolder(\"memory/area/games\")",
            "file.inFolder(\"memory/area/Games\")",
        ),
        (
            "file.folder == \"memory/area/games\"",
            "file.folder == \"memory/area/GAMES\"",
        ),
    ] {
        let vault = games_gone(gone).await?;
        assert_eq!(
            create_over(&vault, new).await?.as_deref(),
            Some("records/base-unnamed"),
            "{gone} / {new}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_new_base_whose_folder_can_share_no_record_with_a_gone_bases_is_accepted() -> Result<(), BoxError> {
    for (gone, new) in [
        ("file.inFolder(\"memory/area/games\")", "file.folder == \"memory/area\""),
        (
            "file.folder == \"memory/area/games\"",
            "file.inFolder(\"memory/area/games/old\")",
        ),
        (
            "file.inFolder(\"memory/area/games\")",
            "file.inFolder(\"memory/area/games-old\")",
        ),
    ] {
        let vault = games_gone(gone).await?;
        assert_eq!(create_over(&vault, new).await?, None, "{gone} / {new}");
    }
    Ok(())
}

#[tokio::test]
async fn a_present_nested_base_and_a_wider_view_are_not_refused_for_a_gone_base() -> Result<(), BoxError> {
    let vault = RecordVault::empty()?;
    vault.put("templates/reading.md", TEMPLATE)?;
    declare(&vault, "games", "file.inFolder(\"memory/area/games\")")?;
    declare(&vault, "old", "file.inFolder(\"memory/area/games/old\")")?;
    let first = server(&vault)?;
    ok(&first, "base_record_create", entry("games")).await?;
    ok(&first, "base_record_create", entry("old")).await?;
    drop(first);
    remove(&vault, "games")?;
    // A view that keeps no records of its own.
    vault.put("memory/all.base", &over("file.inFolder(\"memory/area\")"))?;
    vault.put("memory/note.md", "# A note\n")?;
    let server = server(&vault)?;

    ok(&server, "base_record_create", entry("old")).await?;
    ok(&server, "base_query", json!({"path": "memory/all.base"})).await?;
    ok(&server, "fs_read_text_file", json!({"path": "memory/note.md"})).await?;
    Ok(())
}

#[tokio::test]
async fn a_gone_base_that_never_held_a_record_or_counted_a_key_refuses_nothing() -> Result<(), BoxError> {
    let vault = RecordVault::empty()?;
    vault.put("templates/reading.md", TEMPLATE)?;
    declare(&vault, "games", "file.inFolder(\"memory/area/games\")")?;
    let first = server(&vault)?;
    // An id outside every series counts no key.
    let path = "memory/area/games/one.md";
    ok(
        &first,
        "fs_write_file",
        json!({"path": path, "content": note("one", "a")}),
    )
    .await?;
    ok(&first, "fs_delete_file", json!({"path": path})).await?;
    drop(first);
    remove(&vault, "games")?;

    assert_eq!(create_over(&vault, "file.inFolder(\"memory/area\")").await?, None);
    Ok(())
}

/// A new base with a row of its own that holds nothing, its filters then pointed at the folder of a gone base, with
/// no id in its sidecar. Returns the id of that row.
async fn empty_row_over_gone(vault: &RecordVault) -> Result<String, BoxError> {
    declare(vault, "fresh", "file.inFolder(\"memory/area/fresh\")")?;
    let path = "memory/area/fresh/one.md";
    let first = server(vault)?;
    ok(
        &first,
        "fs_write_file",
        json!({"path": path, "content": note("one", "a")}),
    )
    .await?;
    ok(&first, "fs_delete_file", json!({"path": path})).await?;
    let own = vault.base_id("memory/fresh.md")?;
    let held = vault.file("memory/fresh.md")?;
    vault.put("memory/fresh.md", &held.replace(&format!("base_id: {own}\n"), ""))?;
    vault.put("memory/fresh.base", &over("file.inFolder(\"memory/area/games\")"))?;
    Ok(own)
}

#[tokio::test]
async fn an_empty_row_of_its_own_does_not_let_a_base_past_a_gone_bases_records() -> Result<(), BoxError> {
    let vault = games_gone("file.inFolder(\"memory/area/games\")").await?;
    let own = empty_row_over_gone(&vault).await?;
    let server = server(&vault)?;

    for (tool, arguments) in [
        ("base_query", json!({"path": "memory/fresh.base"})),
        ("base_record_create", entry("fresh")),
    ] {
        assert_eq!(
            refused(&server, tool, arguments).await?,
            "records/base-unnamed",
            "{tool}"
        );
    }
    let body = call(&server, "base_record_create", entry("fresh")).await?;
    let body = body.structured_content.unwrap_or(Value::Null);
    assert!(text(&body, "remediation").contains(&own), "{body}");

    // Named by its sidecar, the row is the base's, and the base is served.
    let held = vault.file("memory/fresh.md")?;
    vault.put(
        "memory/fresh.md",
        &held.replacen("---\n", &format!("---\nbase_id: {own}\n"), 1),
    )?;
    ok(&server, "base_query", json!({"path": "memory/fresh.base"})).await?;
    Ok(())
}

#[tokio::test]
async fn a_row_of_its_own_that_holds_records_is_taken_up_whatever_else_has_gone() -> Result<(), BoxError> {
    let vault = games_gone("file.inFolder(\"memory/area/games\")").await?;
    declare(&vault, "fresh", "file.inFolder(\"memory/area/fresh\")")?;
    let first = server(&vault)?;
    ok(&first, "base_record_create", entry("fresh")).await?;
    drop(first);
    let held = vault.file("memory/fresh.md")?;
    let own = vault.base_id("memory/fresh.md")?;
    vault.put("memory/fresh.md", &held.replace(&format!("base_id: {own}\n"), ""))?;
    vault.put("memory/fresh.base", &over("file.inFolder(\"memory/area\")"))?;

    ok(&server(&vault)?, "base_query", json!({"path": "memory/fresh.base"})).await?;
    Ok(())
}

#[tokio::test]
async fn with_no_database_doctor_says_when_a_stranded_sidecar_could_not_be_looked_for() -> Result<(), BoxError> {
    let vault = RecordVault::empty()?;
    // Deeper than a search for bases goes.
    vault.put(&format!("{}note.md", "deep/".repeat(70)), "# A note\n")?;

    let found = findings(&server(&vault)?).await?;

    assert_eq!(found.len(), 1, "{found:?}");
    let message = text(&found[0], "message");
    assert!(
        message.contains("deep/deep") && message.contains("sidecar"),
        "{found:?}"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn a_copy_does_not_take_the_records_of_a_base_that_cannot_be_looked_at() -> Result<(), BoxError> {
    let vault = shelved().await?;
    vault.put("memory/copy.base", READING_BASE)?;
    vault.put("memory/copy.md", &vault.file("shelf/reading.md")?)?;
    if !close(&vault, 0o000)? {
        return open(&vault);
    }
    let codes = match server(&vault) {
        Ok(server) => Ok(refusals(&server).await),
        Err(error) => Err(error),
    };
    open(&vault)?;

    assert_eq!(codes?, ["records/invalid-declaration"; 3]);
    let paths: Vec<String> = vault.register()?.into_iter().map(|row| row.path).collect();
    assert_eq!(paths, [SHELVED]);
    Ok(())
}
