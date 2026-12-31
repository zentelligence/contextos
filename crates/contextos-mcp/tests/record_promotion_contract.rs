//! Declaring SQLite the primary store of a base that holds notes: the database takes over only once it holds every
//! note, and until then the notes are served as they are and nothing writes under them.

mod support;

use contextos_records::BaseRole;
use serde_json::{Value, json};
use support::record_copy::{
    COPIED, SIDECAR, base_id, columns, database, declare, held, holding, last_key_of, parts, promote, role, written,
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
    assert_eq!(role(vault)?, BaseRole::Primary);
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
    assert_eq!(role(&vault)?, BaseRole::Copy, "a read promotes nothing");

    let created = ok(&server, "base_record_create", book("next")).await?;

    assert_eq!(created["key"], json!("BOOK-008"));
    assert_eq!(role(&vault)?, BaseRole::Primary);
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
            assert_eq!(role(&vault)?, BaseRole::Copy);
        } else {
            assert!(!vault.database().exists(), "nothing changes");
        }

        vault.put(loose, &note("BOOK-008", "next"))?;
        let created = ok(&server, "base_record_create", book("next")).await?;

        assert_eq!(created["key"], json!("BOOK-009"));
        assert_eq!(role(&vault)?, BaseRole::Primary);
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

    assert_eq!(role(&vault)?, BaseRole::Primary);
    assert_eq!(held(&vault)?.len(), 5);
    for (prefix, last) in [("BOOK", 12), ("ZINE", 20), ("MAP", 5), ("OTHER", 30)] {
        assert_eq!(last_key_of(&vault, prefix)?, last, "{prefix}");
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
    database(&vault)?
        .records_of(&base_id(&vault)?, &columns()?)?
        .delete_paths(&[TWO.to_owned()])?;
    promote(&vault, "notes")?;
    let resumed = server(&vault)?;
    assert_promoted(&vault, &resumed).await?;

    // Stopped after the base was registered and before the sidecar was stamped.
    let vault = books(COPIED, 7)?;
    drop(server(&vault)?);
    let id = base_id(&vault)?;
    promote(&vault, "notes")?;
    declare(&vault, &format!("base_id: {}\n", id.as_ref()), "")?;
    let resumed = server(&vault)?;
    assert_eq!(base_id(&vault)?, id);
    assert_promoted(&vault, &resumed).await
}

#[cfg(unix)]
#[tokio::test]
async fn a_sidecar_that_cannot_be_written_stops_the_promotion_before_the_switch() -> Result<(), BoxError> {
    use std::os::unix::fs::PermissionsExt;

    let vault = books(COPIED, 7)?;
    drop(server(&vault)?);
    promote(&vault, "notes")?;
    let id = base_id(&vault)?;
    declare(&vault, &format!("base_id: {}\n", id.as_ref()), "")?;
    let folder = vault.path("memory");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500))?;
    let mut config = vault.configured()?;
    config.vaults[0].index_md.enabled = false;
    config.vaults[0].oplog.enabled = false;

    let started = contextos_mcp::ContextOsServer::try_from(config);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700))?;
    let stopped = started?;

    assert_eq!(vault.register()?[0].role, BaseRole::Copy);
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
    assert_eq!(vault.register()?.len(), 1);
    assert_records(&first).await?;
    assert_records(&second).await
}

#[tokio::test]
async fn no_edit_of_a_sidecar_turns_a_primary_back_into_a_copy() -> Result<(), BoxError> {
    let vault = books(COPIED, 7)?;
    drop(server(&vault)?);
    promote(&vault, "notes")?;
    drop(server(&vault)?);
    let id = base_id(&vault)?;
    vault.put(ONE, "Edited into something else.\n")?;

    declare(&vault, "primary: sqlite\nsecondary: notes", "secondary: sqlite")?;
    let reverted = server(&vault)?;

    assert_eq!(
        refused(&reverted, "base_record_create", book("next")).await?,
        "records/primary-changed"
    );
    assert_eq!(base_id(&vault)?, id);
    assert_eq!(role(&vault)?, BaseRole::Primary);
    assert_eq!(held(&vault)?, [ONE, TWO]);
    Ok(())
}

#[tokio::test]
async fn a_lost_primary_is_not_built_again_from_its_notes() -> Result<(), BoxError> {
    let vault = books(COPIED, 7)?;
    drop(server(&vault)?);
    promote(&vault, "notes")?;
    drop(server(&vault)?);
    std::fs::remove_file(vault.database())?;

    let server = server(&vault)?;

    assert_eq!(
        refused(&server, "base_record_create", book("next")).await?,
        "records/database-missing"
    );
    assert!(!vault.database().exists());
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

    assert_eq!(role(&vault)?, BaseRole::Primary);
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

/// The notes of a folder two bases name belong to neither, so no write to one of them may take them.
#[tokio::test]
async fn neither_of_two_bases_over_one_folder_takes_its_notes() -> Result<(), BoxError> {
    let vault = books(SQLITE, 7)?;
    vault.put("memory/other.base", &vault.file("memory/reading.base")?)?;
    vault.put(
        "memory/other.md",
        &sidecar(0, SQLITE).replace("reading.base|reading", "other.base|other"),
    )?;
    let server = server(&vault)?;

    let code = refused(&server, "base_record_create", book("next")).await?;

    assert_eq!(code, "records/folder-shared");
    assert_eq!(vault.register()?, []);
    assert_files_untouched(&vault)
}

#[tokio::test]
async fn a_copy_that_does_not_hold_exactly_what_the_notes_say_is_not_made_primary() -> Result<(), BoxError> {
    // Each is what a fault in copying would leave: a body or a field other than the note's, and a record of no note.
    let extra = "CREATE TRIGGER faulty AFTER INSERT ON exports BEGIN INSERT INTO records_1 \
                 (_path, id, state, _body, _content_hash, _size, _created, _modified, _revision) \
                 SELECT 'extra.md', 'BOOK-099', state, _body, _content_hash, _size, _created, _modified, _revision \
                 FROM records_1 LIMIT 1; END";
    for (fault, named, reason) in [
        (
            "UPDATE records_1 SET _body = 'Other.' WHERE id = 'BOOK-001'",
            ONE,
            "does not hold it as it is written",
        ),
        (
            "UPDATE records_1 SET pages = 99 WHERE id = 'BOOK-001'",
            ONE,
            "does not hold it as it is written",
        ),
        (extra, "memory/reading/extra.md", "holds a record with no note"),
    ] {
        let vault = books(COPIED, 7)?;
        drop(server(&vault)?);
        rusqlite::Connection::open(vault.database())?.execute_batch(fault)?;
        if fault == extra {
            // Only a note that has changed is copied again, which is what sets the fault off.
            vault.put(TWO, &written("BOOK-007", "done"))?;
        }
        promote(&vault, "notes")?;
        let server = server(&vault)?;

        let message = refusal(&server, "base_record_create", book("next")).await?;

        assert!(message.contains("records/import-incomplete"), "{fault}: {message}");
        assert!(
            message.contains(named) && message.contains(reason),
            "{fault}: {message}"
        );
        assert_eq!(role(&vault)?, BaseRole::Copy, "{fault}");
    }
    Ok(())
}

#[tokio::test]
async fn while_a_base_cannot_be_promoted_a_view_over_its_folder_is_answered_from_the_notes() -> Result<(), BoxError> {
    let vault = books(COPIED, 7)?;
    let loose = "memory/reading/loose.md";
    vault.put(loose, "No frontmatter.\n")?;
    vault.put(
        "memory/shelf.base",
        "filters: file.inFolder(\"memory/reading\")\nviews:\n- type: table\n  name: All\n  order: [file.path]\n",
    )?;
    drop(server(&vault)?);
    promote(&vault, "notes")?;
    let server = server(&vault)?;

    let answer = ok(&server, "base_query", json!({"path": "memory/shelf.base"})).await?;

    for path in [ONE, TWO, loose] {
        assert!(answer["content"].to_string().contains(path), "{path}: {answer}");
    }
    assert_eq!(answer["matched"], json!(3), "{answer}");
    assert_eq!(role(&vault)?, BaseRole::Copy);
    Ok(())
}
