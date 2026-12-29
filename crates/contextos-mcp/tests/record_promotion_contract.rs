//! Declaring SQLite the primary store of a base that holds notes: the database takes over only once it holds every
//! note, and until then the notes are served as they are and nothing writes under them.

mod support;

use contextos_records::{DatabaseRole, database_summary};
use serde_json::{Value, json};
use support::record_copy::{
    COPIED, SIDECAR, database, database_id, declare, held, holding, parts, promote, role, written,
};
use support::record_notes::{read, server};
use support::record_vault::{BoxError, RecordVault, SQLITE, book, note, ok, refused, sidecar};

const ONE: &str = "memory/reading/book-001.md";
const TWO: &str = "memory/reading/shelf/deep/book-007.md";

fn notes() -> [(&'static str, String); 2] {
    [(ONE, written("BOOK-001", "next")), (TWO, written("BOOK-007", "read"))]
}

fn books(declaration: &str, counter: u64) -> Result<RecordVault, BoxError> {
    let notes = notes();
    holding(declaration, counter, &[(ONE, &notes[0].1), (TWO, &notes[1].1)])
}

/// Every record reads with the fields and body its note had.
async fn assert_records(server: &contextos_mcp::ContextOsServer) -> Result<(), BoxError> {
    for (path, original) in notes() {
        assert_eq!(parts(&read(server, path).await?)?, parts(&original)?, "{path}");
    }
    Ok(())
}

fn assert_files_untouched(vault: &RecordVault) -> Result<(), BoxError> {
    for (path, original) in notes() {
        assert_eq!(vault.file(path)?, original, "{path}");
    }
    Ok(())
}

async fn assert_promoted(vault: &RecordVault, server: &contextos_mcp::ContextOsServer) -> Result<(), BoxError> {
    assert_eq!(role(vault)?, DatabaseRole::Primary);
    assert!(!vault.file(SIDECAR)?.contains("database_role"));
    assert_eq!(held(vault)?, [ONE, TWO]);
    assert_records(server).await
}

#[tokio::test]
async fn a_copied_base_is_promoted_when_a_server_starts_and_no_note_is_rewritten() -> Result<(), BoxError> {
    for secondary in ["notes", "none"] {
        let vault = books(COPIED, 9)?;
        drop(server(&vault)?);
        promote(&vault, secondary)?;

        let server = server(&vault)?;

        assert_promoted(&vault, &server).await?;
        assert_files_untouched(&vault)?;
        let created = ok(&server, "base_record_create", book("next")).await?;
        assert_eq!(created["key"], json!("BOOK-010"), "{secondary}");
        assert_files_untouched(&vault)?;
    }
    Ok(())
}

#[tokio::test]
async fn a_base_is_promoted_by_the_edit_that_declares_it() -> Result<(), BoxError> {
    let vault = books(COPIED, 7)?;
    let server = server(&vault)?;

    ok(
        &server,
        "frontmatter_update",
        json!({"path": SIDECAR, "patch": {"primary": "sqlite", "secondary": "notes"}}),
    )
    .await?;

    assert_promoted(&vault, &server).await?;
    assert_files_untouched(&vault)
}

#[tokio::test]
async fn a_base_declared_while_a_server_runs_is_promoted_at_its_first_write() -> Result<(), BoxError> {
    let vault = books(COPIED, 7)?;
    let server = server(&vault)?;
    promote(&vault, "notes")?;
    assert_records(&server).await?;
    assert_eq!(role(&vault)?, DatabaseRole::Secondary, "a read promotes nothing");

    let created = ok(&server, "base_record_create", book("next")).await?;

    assert_eq!(created["key"], json!("BOOK-008"));
    assert_eq!(role(&vault)?, DatabaseRole::Primary);
    Ok(())
}

#[tokio::test]
async fn after_promotion_old_notes_follow_their_records_and_none_is_deleted() -> Result<(), BoxError> {
    let vault = books(COPIED, 7)?;
    drop(server(&vault)?);
    promote(&vault, "none")?;
    let server = server(&vault)?;
    let moved = "memory/reading/done/book-007.md";

    ok(&server, "fs_move_file", json!({"source": TWO, "destination": moved})).await?;
    ok(
        &server,
        "frontmatter_update",
        json!({"path": ONE, "patch": {"pages": 99}}),
    )
    .await?;

    assert_eq!(vault.file(moved)?, notes()[1].1);
    assert_eq!(
        vault.file(ONE)?,
        notes()[0].1,
        "with no secondary a note is not rewritten"
    );
    ok(&server, "fs_delete_file", json!({"path": moved, "hard": true})).await?;
    assert!(!vault.path(moved).exists());
    Ok(())
}

async fn refusal(
    server: &contextos_mcp::ContextOsServer,
    name: &'static str,
    arguments: Value,
) -> Result<String, BoxError> {
    let result = support::record_vault::call(server, name, arguments).await?;
    let body = result.structured_content.unwrap_or(Value::Null);
    assert_eq!(result.is_error, Some(true), "{name} was not refused: {body}");
    assert_eq!(body["code"], json!("records/import-incomplete"), "{name}: {body}");
    Ok(body.to_string())
}

/// Every way of writing to, moving, or deleting what an unpromoted base holds is refused.
async fn assert_nothing_writes(server: &contextos_mcp::ContextOsServer) -> Result<(), BoxError> {
    for (tool, arguments) in [
        ("base_record_create", book("next")),
        (
            "fs_write_file",
            json!({"path": ONE, "content": note("BOOK-001", "a"), "force": true}),
        ),
        (
            "fs_write_file",
            json!({"path": "memory/reading/new.md", "content": note("new", "a")}),
        ),
        ("frontmatter_update", json!({"path": ONE, "patch": {"pages": 3}})),
        (
            "fs_edit_file",
            json!({"path": ONE, "edits": [{"old_text": "Body", "new_text": "Changed"}]}),
        ),
        (
            "fs_move_file",
            json!({"source": ONE, "destination": "memory/elsewhere.md"}),
        ),
        (
            "fs_move_file",
            json!({"source": "memory/reading", "destination": "memory/shelved"}),
        ),
        ("fs_delete_file", json!({"path": ONE, "hard": true})),
    ] {
        refusal(server, tool, arguments).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_base_with_an_unfit_note_is_refused_until_the_note_is_corrected() -> Result<(), BoxError> {
    for declared_first in [true, false] {
        let vault = books(if declared_first { COPIED } else { SQLITE }, 7)?;
        let loose = "memory/reading/loose.md";
        vault.put(loose, "No frontmatter.\n")?;
        drop(server(&vault)?);
        if declared_first {
            promote(&vault, "notes")?;
        }

        let server = server(&vault)?;

        let message = refusal(&server, "base_record_create", book("next")).await?;
        assert!(
            message.contains(loose) && message.contains("\\\"state\\\""),
            "{message}"
        );
        assert_nothing_writes(&server).await?;
        assert_files_untouched(&vault)?;
        assert_eq!(read(&server, loose).await?, "No frontmatter.\n");
        assert_records(&server).await?;
        let listing = ok(&server, "fs_list_directory", json!({"path": "memory/reading"})).await?;
        assert!(listing.to_string().contains("loose.md"), "{listing}");
        assert!(
            refusal(&server, "base_query", json!({"path": "memory/reading.base"}))
                .await?
                .contains(loose)
        );
        if declared_first {
            assert_eq!(role(&vault)?, DatabaseRole::Secondary);
        } else {
            assert_eq!(vault.databases()?.len(), 0, "nothing changes");
        }

        vault.put(loose, &note("BOOK-008", "next"))?;
        let created = ok(&server, "base_record_create", book("next")).await?;

        assert_eq!(created["key"], json!("BOOK-009"));
        assert_eq!(role(&vault)?, DatabaseRole::Primary);
        assert_eq!(held(&vault)?.len(), 4);
    }
    Ok(())
}

#[tokio::test]
async fn a_refusal_names_ten_notes_and_counts_the_rest() -> Result<(), BoxError> {
    let vault = books(SQLITE, 7)?;
    for number in 10..23 {
        vault.put(&format!("memory/reading/loose-{number}.md"), "Loose.\n")?;
    }
    let server = server(&vault)?;

    let message = refusal(&server, "base_record_create", book("next")).await?;

    assert!(
        message.contains("loose-19.md") && !message.contains("loose-20.md"),
        "{message}"
    );
    assert!(
        message.contains("13 of its notes") && message.contains("3 more"),
        "{message}"
    );
    Ok(())
}

#[tokio::test]
async fn going_straight_to_sqlite_imports_notes_and_carries_every_series_past_its_gaps() -> Result<(), BoxError> {
    let vault = holding(SQLITE, 0, &[])?;
    vault.put(
        SIDECAR,
        &sidecar(0, SQLITE).replace(
            "key_prefixes:\n  BOOK: 0\n",
            "key_prefixes:\n  BOOK: 4\n  ZINE: 20\n  MAP: 0\n",
        ),
    )?;
    for (path, id) in [
        ("memory/reading/a.md", "BOOK-002"),
        ("memory/reading/x/b.md", "BOOK-012"),
        ("memory/reading/x/y/z/c.md", "ZINE-003"),
        ("memory/reading/d.md", "MAP-005"),
        ("memory/reading/e.md", "OTHER-030"),
    ] {
        vault.put(path, &written(id, "next"))?;
    }

    let server = server(&vault)?;

    assert_eq!(role(&vault)?, DatabaseRole::Primary);
    assert_eq!(held(&vault)?.len(), 5);
    let database = database(&vault)?;
    for (prefix, last) in [("BOOK", 12), ("ZINE", 20), ("MAP", 5), ("OTHER", 30)] {
        assert_eq!(database.last_key(prefix)?, last, "{prefix}");
    }
    let mut zine = book("next");
    zine["prefix"] = json!("ZINE");
    assert_eq!(ok(&server, "base_record_create", zine).await?["key"], json!("ZINE-021"));
    Ok(())
}

#[tokio::test]
async fn a_base_whose_notes_were_all_deleted_keeps_its_count() -> Result<(), BoxError> {
    let vault = holding(SQLITE, 5, &[])?;
    let server = server(&vault)?;

    assert_eq!(
        ok(&server, "base_record_create", book("next")).await?["key"],
        json!("BOOK-006")
    );
    Ok(())
}

#[tokio::test]
async fn an_interrupted_promotion_leaves_the_notes_in_charge_and_finishes_later() -> Result<(), BoxError> {
    // Stopped part of the way through copying: the database holds some of the notes and is still a copy.
    let vault = books(COPIED, 7)?;
    drop(server(&vault)?);
    database(&vault)?.delete_paths(&[TWO.to_owned()])?;
    promote(&vault, "notes")?;
    let resumed = server(&vault)?;
    assert_promoted(&vault, &resumed).await?;

    // Stopped after the sidecar stopped calling it a copy and before the database was made primary.
    let vault = books(COPIED, 7)?;
    drop(server(&vault)?);
    promote(&vault, "notes")?;
    declare(&vault, "database_role: secondary\n", "")?;
    let resumed = server(&vault)?;
    assert_promoted(&vault, &resumed).await?;

    // Stopped before the sidecar was stamped at all.
    let vault = books(COPIED, 7)?;
    drop(server(&vault)?);
    let id = database_id(&vault)?;
    promote(&vault, "notes")?;
    declare(&vault, "database_role: secondary\n", "")?;
    declare(&vault, &format!("database_id: {}\n", id.as_ref()), "")?;
    let resumed = server(&vault)?;
    assert_eq!(database_id(&vault)?, id);
    assert_promoted(&vault, &resumed).await
}

#[cfg(unix)]
#[tokio::test]
async fn a_sidecar_that_cannot_be_written_stops_the_promotion_before_the_switch() -> Result<(), BoxError> {
    use std::os::unix::fs::PermissionsExt;

    let vault = books(COPIED, 7)?;
    drop(server(&vault)?);
    promote(&vault, "notes")?;
    let folder = vault.path("memory");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500))?;
    let mut config = RecordVault::config(vault.vault.path(), vault.state.path())?;
    config.vaults[0].index_md.enabled = false;
    config.vaults[0].oplog.enabled = false;

    let started = contextos_mcp::ContextOsServer::try_from(config);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700))?;
    let stopped = started?;

    assert_eq!(role(&vault)?, DatabaseRole::Secondary);
    assert_records(&stopped).await?;
    assert_files_untouched(&vault)?;
    drop(stopped);
    let resumed = server(&vault)?;
    assert_promoted(&vault, &resumed).await
}

#[tokio::test]
async fn two_servers_agree_on_which_store_holds_the_records() -> Result<(), BoxError> {
    let vault = books(COPIED, 7)?;
    let first = server(&vault)?;
    let second = server(&vault)?;
    ok(&first, "fs_read_text_file", json!({"path": ONE})).await?;
    ok(&second, "fs_read_text_file", json!({"path": ONE})).await?;
    promote(&vault, "notes")?;

    ok(&first, "base_record_create", book("next")).await?;
    let created = ok(&second, "base_record_create", book("next")).await?;

    assert_eq!(created["key"], json!("BOOK-009"));
    assert_eq!(vault.databases()?.len(), 1);
    assert_records(&first).await?;
    assert_records(&second).await
}

#[tokio::test]
async fn no_edit_of_a_sidecar_turns_a_primary_back_into_a_copy() -> Result<(), BoxError> {
    let vault = books(COPIED, 7)?;
    drop(server(&vault)?);
    promote(&vault, "notes")?;
    drop(server(&vault)?);
    let id = database_id(&vault)?;
    vault.put(ONE, "Edited into something else.\n")?;

    declare(
        &vault,
        "primary: sqlite\nsecondary: notes",
        "secondary: sqlite\ndatabase_role: secondary",
    )?;
    let reverted = server(&vault)?;

    assert_eq!(
        refused(&reverted, "base_record_create", book("next")).await?,
        "records/primary-changed"
    );
    let summary = database_summary(vault.state.path(), &id)?.ok_or("no database")?;
    assert_eq!(summary.role, DatabaseRole::Primary);
    assert_eq!(held(&vault)?, [ONE, TWO]);
    Ok(())
}

#[tokio::test]
async fn a_lost_primary_is_not_built_again_from_its_notes() -> Result<(), BoxError> {
    let vault = books(COPIED, 7)?;
    drop(server(&vault)?);
    promote(&vault, "notes")?;
    drop(server(&vault)?);
    std::fs::remove_dir_all(vault.state.path().join("records"))?;

    for (from, to, code) in [
        ("secondary: notes", "secondary: notes", "records/database-missing"),
        (
            "primary: sqlite\nsecondary: notes",
            "secondary: sqlite",
            "records/primary-changed",
        ),
    ] {
        if from != to {
            declare(&vault, from, to)?;
        }
        let server = server(&vault)?;
        assert_eq!(refused(&server, "base_record_create", book("next")).await?, code);
        assert_eq!(vault.databases()?.len(), 0);
    }
    Ok(())
}

#[tokio::test]
async fn a_note_edited_between_the_stages_is_the_record_that_is_promoted() -> Result<(), BoxError> {
    let vault = books(COPIED, 7)?;
    drop(server(&vault)?);
    let edited = written("BOOK-001", "reading");
    vault.put(ONE, &edited)?;
    promote(&vault, "notes")?;

    let server = server(&vault)?;

    assert_eq!(role(&vault)?, DatabaseRole::Primary);
    assert_eq!(parts(&read(&server, ONE).await?)?, parts(&edited)?);
    assert_eq!(vault.file(ONE)?, edited);
    Ok(())
}

#[tokio::test]
async fn a_promoted_record_keeps_its_times_and_its_note_is_rewritten_only_when_it_changes() -> Result<(), BoxError> {
    let vault = books(COPIED, 7)?;
    let copied = server(&vault)?;
    let before = ok(&copied, "fs_get_file_info", json!({"path": ONE})).await?;
    drop(copied);
    promote(&vault, "notes")?;
    drop(server(&vault)?);

    // A server started after the switch finds nothing left to do.
    let server = server(&vault)?;

    let after = ok(&server, "fs_get_file_info", json!({"path": ONE})).await?;
    assert_eq!(after["modified"], before["modified"]);
    assert_files_untouched(&vault)?;
    ok(
        &server,
        "frontmatter_update",
        json!({"path": ONE, "patch": {"pages": 99}}),
    )
    .await?;
    assert_eq!(vault.file(ONE)?, read(&server, ONE).await?);
    assert_eq!(vault.file(TWO)?, notes()[1].1);
    Ok(())
}
