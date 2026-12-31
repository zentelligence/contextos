//! A SQLite-primary base with `secondary: notes`: every record is also written as a note at its own path, and the
//! database stays the only thing read.

mod support;

use serde_json::{Value, json};
use support::record_copy::{base_id, columns, database, stored};
use support::record_notes::{FIRST, NOTES, SECOND, WITHOUT_NOTES, paged, read, redeclare, server, warned};
use support::record_vault::{BoxError, READING_BASE, RecordVault, book, note, ok, refused, sidecar};

fn notes_vault() -> Result<RecordVault, BoxError> {
    RecordVault::declared(NOTES)
}

#[tokio::test]
async fn a_created_record_is_also_written_as_a_note_with_the_text_a_read_returns() -> Result<(), BoxError> {
    let vault = notes_vault()?;
    let server = server(&vault)?;

    let created = ok(&server, "base_record_create", book("next")).await?;

    assert_eq!(vault.file(FIRST)?, read(&server, FIRST).await?);
    let info = ok(&server, "fs_get_file_info", json!({"path": FIRST})).await?;
    assert_eq!(info["content_hash"], created["content_hash"]);
    Ok(())
}

#[tokio::test]
async fn every_way_of_changing_a_record_brings_its_note_into_line() -> Result<(), BoxError> {
    let vault = notes_vault()?;
    let server = server(&vault)?;
    let path = "memory/reading/dune.md";

    ok(
        &server,
        "fs_write_file",
        json!({"path": path, "content": note("dune", "a")}),
    )
    .await?;
    assert_eq!(vault.file(path)?, read(&server, path).await?);
    let before = vault.file(path)?;
    ok(&server, "frontmatter_update", paged(path, 7)).await?;
    assert_ne!(vault.file(path)?, before);
    assert_eq!(vault.file(path)?, read(&server, path).await?);
    ok(
        &server,
        "fs_edit_file",
        json!({"path": path, "edits": [{"old_text": "Body of dune.", "new_text": "Edited through a tool."}]}),
    )
    .await?;
    assert!(vault.file(path)?.contains("Edited through a tool."));
    assert_eq!(vault.file(path)?, read(&server, path).await?);

    let moved = "memory/reading/shelf/dune.md";
    ok(&server, "fs_move_file", json!({"source": path, "destination": moved})).await?;
    assert!(!vault.path(path).exists());
    assert_eq!(vault.file(moved)?, read(&server, moved).await?);
    let shelved = "memory/reading/done/dune.md";
    ok(
        &server,
        "fs_move_file",
        json!({"source": "memory/reading/shelf", "destination": "memory/reading/done"}),
    )
    .await?;
    assert!(!vault.path(moved).exists());
    assert_eq!(vault.file(shelved)?, read(&server, shelved).await?);
    ok(&server, "frontmatter_update", paged(shelved, 8)).await?;
    assert_eq!(vault.file(shelved)?, read(&server, shelved).await?);

    ok(&server, "fs_delete_file", json!({"path": shelved, "hard": true})).await?;
    assert!(!vault.path(shelved).exists());
    assert_eq!(
        refused(&server, "fs_read_text_file", json!({"path": shelved})).await?,
        "path/not-found"
    );
    Ok(())
}

#[tokio::test]
async fn a_note_deleted_by_hand_is_written_again_at_the_next_write_to_its_record() -> Result<(), BoxError> {
    let vault = notes_vault()?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", book("next")).await?;
    std::fs::remove_file(vault.path(FIRST))?;

    ok(&server, "frontmatter_update", paged(FIRST, 11)).await?;

    assert_eq!(vault.file(FIRST)?, read(&server, FIRST).await?);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn a_note_that_could_not_be_written_is_a_warning_and_is_written_after_a_restart() -> Result<(), BoxError> {
    use std::os::unix::fs::PermissionsExt;

    let vault = notes_vault()?;
    // A managed index could not be written there either, and is not what this is about.
    let mut config = vault.configured()?;
    config.vaults[0].index_md.enabled = false;
    let server = contextos_mcp::ContextOsServer::try_from(config)?;
    let path = "memory/reading/shelf/dune.md";
    let shelf = vault.path("memory/reading/shelf");
    std::fs::create_dir_all(&shelf)?;
    std::fs::set_permissions(&shelf, std::fs::Permissions::from_mode(0o500))?;

    let codes = warned(
        &server,
        "fs_write_file",
        json!({"path": path, "content": note("dune", "a")}),
        path,
    )
    .await;
    std::fs::set_permissions(&shelf, std::fs::Permissions::from_mode(0o700))?;

    assert_eq!(codes?, ["records/note-failed"]);
    assert!(!vault.path(path).exists());
    let held = read(&server, path).await?;
    drop(server);
    let restarted = support::record_notes::server(&vault)?;
    assert_eq!(vault.file(path)?, held);
    ok(&restarted, "frontmatter_update", paged(path, 3)).await?;
    assert_eq!(vault.file(path)?, read(&restarted, path).await?);
    Ok(())
}

#[tokio::test]
async fn turning_notes_on_writes_them_for_existing_records_and_turning_them_off_leaves_them() -> Result<(), BoxError> {
    let vault = RecordVault::declared(WITHOUT_NOTES)?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", book("next")).await?;
    assert!(!vault.path(FIRST).exists());

    redeclare(&vault, "secondary: none", "secondary: notes")?;
    ok(&server, "base_record_create", book("next")).await?;

    assert_eq!(vault.file(FIRST)?, read(&server, FIRST).await?);
    assert_eq!(vault.file(SECOND)?, read(&server, SECOND).await?);

    redeclare(&vault, "secondary: notes", "secondary: none")?;
    let left = vault.file(FIRST)?;
    ok(&server, "frontmatter_update", paged(FIRST, 99)).await?;
    ok(&server, "base_record_create", book("next")).await?;
    drop(server);
    let restarted = support::record_notes::server(&vault)?;

    assert_eq!(vault.file(FIRST)?, left, "a note left behind is no longer updated");
    assert!(read(&restarted, FIRST).await?.contains("pages: 99"));
    assert!(!vault.path("memory/reading/book-003.md").exists());
    Ok(())
}

#[tokio::test]
async fn turning_notes_on_writes_them_when_a_server_starts() -> Result<(), BoxError> {
    let vault = RecordVault::declared(WITHOUT_NOTES)?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", book("next")).await?;
    drop(server);

    redeclare(&vault, "secondary: none", "secondary: notes")?;
    let restarted = support::record_notes::server(&vault)?;

    assert_eq!(vault.file(FIRST)?, read(&restarted, FIRST).await?);
    Ok(())
}

#[tokio::test]
async fn a_base_without_notes_gets_none() -> Result<(), BoxError> {
    let vault = RecordVault::declared(WITHOUT_NOTES)?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", book("next")).await?;
    drop(server);
    let restarted = support::record_notes::server(&vault)?;
    ok(&restarted, "frontmatter_update", paged(FIRST, 2)).await?;

    assert!(!vault.path(FIRST).exists());
    Ok(())
}

#[tokio::test]
async fn a_file_that_was_not_generated_is_never_touched() -> Result<(), BoxError> {
    let vault = RecordVault::declared(WITHOUT_NOTES)?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", book("next")).await?;
    ok(&server, "base_record_create", book("next")).await?;
    let own = "Written by hand.\n";
    vault.put(FIRST, own)?;
    vault.put(SECOND, own)?;
    redeclare(&vault, "secondary: none", "secondary: notes")?;

    let updated = warned(&server, "frontmatter_update", paged(FIRST, 4), "memory/reading/book-00").await?;
    assert_eq!(updated, ["records/note-not-ours", "records/note-not-ours"]);
    assert_eq!(vault.file(FIRST)?, own);

    let moved = "memory/reading/shelf/book-001.md";
    let codes = warned(
        &server,
        "fs_move_file",
        json!({"source": FIRST, "destination": moved}),
        "memory/reading/",
    )
    .await?;
    assert!(codes.contains(&"records/note-not-ours".to_owned()), "{codes:?}");
    assert_eq!(vault.file(FIRST)?, own, "the file stays where its author put it");
    assert_eq!(vault.file(moved)?, read(&server, moved).await?);

    let codes = warned(
        &server,
        "fs_delete_file",
        json!({"path": SECOND, "hard": true}),
        "memory/reading/",
    )
    .await?;
    assert!(codes.contains(&"records/note-not-ours".to_owned()), "{codes:?}");
    assert_eq!(vault.file(SECOND)?, own);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_at_a_note_path_is_not_followed() -> Result<(), BoxError> {
    let vault = RecordVault::declared(WITHOUT_NOTES)?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", book("next")).await?;
    let elsewhere = "Somewhere else.\n";
    vault.put("memory/elsewhere.md", elsewhere)?;
    std::fs::create_dir_all(vault.path("memory/reading"))?;
    std::os::unix::fs::symlink(vault.path("memory/elsewhere.md"), vault.path(FIRST))?;
    redeclare(&vault, "secondary: none", "secondary: notes")?;

    let codes = warned(&server, "base_record_create", book("next"), FIRST).await?;

    assert_eq!(codes, ["records/note-failed"]);
    assert_eq!(vault.file("memory/elsewhere.md")?, elsewhere);
    assert!(std::fs::symlink_metadata(vault.path(FIRST))?.is_symlink());
    Ok(())
}

#[tokio::test]
async fn a_record_with_a_note_is_found_once_by_search_and_views() -> Result<(), BoxError> {
    let vault = notes_vault()?;
    let mut config = vault.configured()?;
    config.vaults[0].search.text = true;
    let server = contextos_mcp::ContextOsServer::try_from(config)?;
    let mut sandworm = book("next");
    sandworm["content"] = json!("A sandworm.\n");

    ok(&server, "base_record_create", sandworm).await?;

    let found = ok(&server, "query_text", json!({"query": "sandworm", "limit": 50})).await?;
    assert_eq!(found.to_string().matches(FIRST).count(), 1, "{found}");
    let view = ok(
        &server,
        "base_query",
        json!({"path": "memory/reading.base", "ids": ["BOOK-001"], "include_content": true}),
    )
    .await?;
    assert_eq!(view["records"].as_array().map(Vec::len), Some(1), "{view}");
    Ok(())
}

#[tokio::test]
async fn two_servers_keep_one_note_without_fighting() -> Result<(), BoxError> {
    let vault = notes_vault()?;
    let first = server(&vault)?;
    let second = server(&vault)?;

    ok(&first, "base_record_create", book("next")).await?;
    ok(&second, "frontmatter_update", paged(FIRST, 21)).await?;
    ok(&first, "frontmatter_update", paged(FIRST, 22)).await?;
    ok(&second, "base_record_create", book("next")).await?;

    assert_eq!(vault.file(FIRST)?, read(&first, FIRST).await?);
    assert!(vault.file(FIRST)?.contains("pages: 22"));
    assert_eq!(vault.file(SECOND)?, read(&first, SECOND).await?);
    Ok(())
}

/// The text of `path` in the last commit, or `None` when the commit does not hold it.
fn committed(vault: &RecordVault, path: &str) -> Result<Option<String>, BoxError> {
    let repository = git2::Repository::open(vault.vault.path())?;
    let tree = repository.head()?.peel_to_tree()?;
    let Ok(entry) = tree.get_path(std::path::Path::new(path)) else {
        return Ok(None);
    };
    let blob = repository.find_blob(entry.id())?;
    Ok(Some(String::from_utf8(blob.content().to_vec())?))
}

#[tokio::test]
async fn a_generated_note_is_committed_with_each_change_to_its_record() -> Result<(), BoxError> {
    let vault = notes_vault()?;
    let mut config = vault.configured()?;
    config.vaults[0].git.enabled = true;
    config.vaults[0].git.destructive_delete = true;
    let server = contextos_mcp::ContextOsServer::try_from(config)?;
    ok(&server, "git_init", json!({})).await?;
    server.flush_git()?;

    ok(&server, "base_record_create", book("next")).await?;
    server.flush_git()?;
    assert_eq!(committed(&vault, FIRST)?, Some(read(&server, FIRST).await?));
    ok(&server, "frontmatter_update", paged(FIRST, 5)).await?;
    server.flush_git()?;
    assert_eq!(committed(&vault, FIRST)?, Some(read(&server, FIRST).await?));
    let moved = "memory/reading/done/book-001.md";
    ok(&server, "fs_move_file", json!({"source": FIRST, "destination": moved})).await?;
    server.flush_git()?;
    assert_eq!(committed(&vault, FIRST)?, None);
    assert_eq!(committed(&vault, moved)?, Some(read(&server, moved).await?));
    ok(&server, "fs_delete_file", json!({"path": moved, "hard": true})).await?;
    server.flush_git()?;
    assert_eq!(committed(&vault, moved)?, None);

    let status: Value = ok(&server, "git_status", json!({})).await?;
    assert!(!status.to_string().contains("book-001"), "{status}");
    Ok(())
}

#[tokio::test]
async fn notes_written_while_healing_are_committed() -> Result<(), BoxError> {
    let vault = RecordVault::declared(WITHOUT_NOTES)?;
    let mut config = vault.configured()?;
    config.vaults[0].git.enabled = true;
    config.vaults[0].git.destructive_delete = true;
    let server = contextos_mcp::ContextOsServer::try_from(config)?;
    ok(&server, "git_init", json!({})).await?;
    ok(&server, "base_record_create", book("next")).await?;
    server.flush_git()?;
    redeclare(&vault, "secondary: none", "secondary: notes")?;

    ok(&server, "base_record_create", book("next")).await?;
    server.flush_git()?;

    assert_eq!(committed(&vault, FIRST)?, Some(read(&server, FIRST).await?));
    assert_eq!(committed(&vault, SECOND)?, Some(read(&server, SECOND).await?));
    Ok(())
}

#[tokio::test]
async fn a_server_starting_while_the_vault_is_being_written_does_not_wait_and_leaves_the_notes() -> Result<(), BoxError>
{
    let vault = RecordVault::declared(WITHOUT_NOTES)?;
    let first = server(&vault)?;
    ok(&first, "base_record_create", book("next")).await?;
    redeclare(&vault, "secondary: none", "secondary: notes")?;

    let held = contextos_fs::lock_host(
        &vault.state.path().join(contextos_fs::HOST_WRITE_LOCK),
        std::time::Duration::ZERO,
    )?;
    // An unmanaged vault, so that nothing else done as a server starts waits for the lock.
    let mut config = vault.configured()?;
    config.vaults[0].managed = false;
    let second = contextos_mcp::ContextOsServer::try_from(config)?;
    // A read needs no lock either.
    read(&second, FIRST).await?;
    assert!(!vault.path(FIRST).exists());
    drop(held);
    ok(&second, "base_record_create", book("next")).await?;

    assert_eq!(vault.file(FIRST)?, read(&second, FIRST).await?);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn a_note_that_could_not_be_removed_is_removed_when_a_server_starts() -> Result<(), BoxError> {
    use std::os::unix::fs::PermissionsExt;

    let vault = notes_vault()?;
    let mut config = vault.configured()?;
    config.vaults[0].index_md.enabled = false;
    config.vaults[0].git.destructive_delete = true;
    let first = contextos_mcp::ContextOsServer::try_from(config)?;
    let path = "memory/reading/shelf/dune.md";
    ok(
        &first,
        "fs_write_file",
        json!({"path": path, "content": note("dune", "a")}),
    )
    .await?;
    let shelf = vault.path("memory/reading/shelf");
    std::fs::set_permissions(&shelf, std::fs::Permissions::from_mode(0o500))?;

    let codes = warned(&first, "fs_delete_file", json!({"path": path, "hard": true}), path).await;
    std::fs::set_permissions(&shelf, std::fs::Permissions::from_mode(0o700))?;

    assert_eq!(codes?, ["records/note-failed"]);
    assert!(vault.path(path).exists());
    let _restarted = server(&vault)?;
    assert!(!vault.path(path).exists());
    Ok(())
}

#[tokio::test]
async fn a_file_holding_exactly_the_record_is_taken_up_as_its_note() -> Result<(), BoxError> {
    let vault = RecordVault::declared(WITHOUT_NOTES)?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", book("next")).await?;
    let held = read(&server, FIRST).await?;
    // As a note written just before a crash would be: on disk, with nothing yet saying so.
    vault.put(FIRST, &held)?;
    redeclare(&vault, "secondary: none", "secondary: notes")?;

    ok(&server, "base_record_create", book("next")).await?;
    ok(&server, "frontmatter_update", paged(FIRST, 12)).await?;

    assert_eq!(vault.file(FIRST)?, read(&server, FIRST).await?);
    Ok(())
}

#[tokio::test]
async fn a_record_a_narrower_base_has_taken_over_gets_no_note_from_the_wider_one() -> Result<(), BoxError> {
    let vault = RecordVault::declared(WITHOUT_NOTES)?;
    let server = server(&vault)?;
    let shelved = "memory/reading/shelf/dune.md";
    ok(
        &server,
        "fs_write_file",
        json!({"path": shelved, "content": note("dune", "a")}),
    )
    .await?;
    let narrower = READING_BASE.replace("memory/reading", "memory/reading/shelf");
    vault.put("memory/reading/shelf/shelf.base", &narrower)?;
    vault.put(
        "memory/reading/shelf/shelf.md",
        &support::record_vault::sidecar(0, support::record_vault::SQLITE),
    )?;
    redeclare(&vault, "secondary: none", "secondary: notes")?;
    let restarted = support::record_notes::server(&vault)?;

    ok(&restarted, "base_record_create", book("next")).await?;

    assert!(vault.path(FIRST).exists());
    assert!(!vault.path(shelved).exists());
    Ok(())
}

/// A removal left to do, as a server stopped after its delete would leave it, must not reach the note another base has
/// since written for a record of its own at that path.
#[tokio::test]
async fn a_note_left_to_remove_is_given_up_to_the_base_that_has_taken_its_path() -> Result<(), BoxError> {
    let vault = notes_vault()?;
    let server = server(&vault)?;
    let path = "memory/reading/shelf/dune.md";
    ok(
        &server,
        "fs_write_file",
        json!({"path": path, "content": note("dune", "a")}),
    )
    .await?;
    let held = stored(&vault, path)?.record.content_hash;
    database(&vault)?
        .records_of(&base_id(&vault)?, &columns()?)?
        .delete(path, &held)?;
    std::fs::remove_file(vault.path(path))?;
    vault.put(
        "memory/shelf.base",
        &READING_BASE.replace("memory/reading", "memory/reading/shelf"),
    )?;
    vault.put(
        "memory/shelf.md",
        &sidecar(0, NOTES).replace("reading.base|reading", "shelf.base|shelf"),
    )?;
    ok(
        &server,
        "fs_write_file",
        json!({"path": path, "content": note("dune", "b")}),
    )
    .await?;
    let taken = vault.file(path)?;

    // Any write to the first base looks at what it has left to do.
    ok(&server, "base_record_create", book("next")).await?;

    assert_eq!(vault.file(path)?, taken);
    Ok(())
}
