//! A base of notes with `secondary: sqlite`: the notes stay the only truth and behave as those of any base of notes,
//! and the database holds a copy of each note that fits its columns.

mod support;

use contextos_records::BaseRole;
use serde_json::{Value, json};
use support::record_copy::{
    COPIED, SIDECAR, base_id, declare, held, holding, last_key, parts, promote, role, stored, written,
};
use support::record_notes::{read, server, warned};
use support::record_vault::{BoxError, RecordVault, TEMPLATE, book, note, ok, refused};

const ONE: &str = "memory/reading/book-001.md";
const TWO: &str = "memory/reading/shelf/book-002.md";

fn two_books() -> Result<RecordVault, BoxError> {
    holding(
        COPIED,
        2,
        &[(ONE, &written("BOOK-001", "next")), (TWO, &written("BOOK-002", "read"))],
    )
}

/// Every record of the copy has its note's fields and body.
fn assert_copied(vault: &RecordVault, paths: &[&str]) -> Result<(), BoxError> {
    assert_eq!(held(vault)?, paths);
    for path in paths {
        let (fields, body) = parts(&vault.file(path)?)?;
        let stored = stored(vault, path)?.record;
        assert_eq!(stored.frontmatter, fields, "{path}");
        assert_eq!(stored.body, body, "{path}");
    }
    Ok(())
}

#[tokio::test]
async fn a_server_that_starts_copies_every_note_and_changes_none() -> Result<(), BoxError> {
    let vault = two_books()?;
    let before = [vault.file(ONE)?, vault.file(TWO)?];

    let server = server(&vault)?;

    assert_eq!(role(&vault)?, BaseRole::Copy);
    assert_eq!(vault.register()?.len(), 1);
    assert!(
        !vault.file(SIDECAR)?.contains("database"),
        "the register alone says it is a copy"
    );
    assert_copied(&vault, &[ONE, TWO])?;
    assert_eq!([vault.file(ONE)?, vault.file(TWO)?], before);
    assert_eq!(read(&server, ONE).await?, before[0]);
    assert_eq!(last_key(&vault)?, 2);
    Ok(())
}

#[tokio::test]
async fn keys_and_conflict_checks_stay_those_of_a_base_of_notes_and_each_change_is_copied() -> Result<(), BoxError> {
    let vault = holding(COPIED, 0, &[])?;
    let server = server(&vault)?;

    let created = ok(&server, "base_record_create", book("next")).await?;
    assert_eq!(created["key"], json!("BOOK-001"));
    assert!(vault.file(SIDECAR)?.contains("BOOK: 1"));
    assert!(vault.file(ONE)?.contains("id: BOOK-001"));
    assert_copied(&vault, &[ONE])?;
    assert_eq!(read(&server, ONE).await?, vault.file(ONE)?);

    assert_eq!(
        refused(
            &server,
            "fs_write_file",
            json!({"path": ONE, "content": note("BOOK-001", "a"), "expected_hash": "0".repeat(64)})
        )
        .await?,
        "io/conflict"
    );
    ok(
        &server,
        "frontmatter_update",
        json!({"path": ONE, "patch": {"pages": 3}}),
    )
    .await?;
    assert_copied(&vault, &[ONE])?;
    ok(&server, "fs_move_file", json!({"source": ONE, "destination": TWO})).await?;
    assert_copied(&vault, &[TWO])?;
    ok(&server, "fs_delete_file", json!({"path": TWO, "hard": true})).await?;
    assert_copied(&vault, &[])?;
    assert_eq!(last_key(&vault)?, 1, "a number is never given back");
    Ok(())
}

#[tokio::test]
async fn a_note_edited_outside_the_server_is_copied_again_at_a_start_and_at_a_write() -> Result<(), BoxError> {
    let vault = two_books()?;
    drop(server(&vault)?);

    vault.put(ONE, &written("BOOK-001", "reading"))?;
    std::fs::remove_file(vault.path(TWO))?;
    let server = server(&vault)?;
    assert_copied(&vault, &[ONE])?;

    vault.put(TWO, &written("BOOK-002", "done"))?;
    ok(&server, "base_record_create", book("next")).await?;
    assert_copied(&vault, &[ONE, "memory/reading/book-003.md", TWO])?;
    Ok(())
}

/// Each kind of note that cannot be held, by file name, with what its report says.
fn unfit() -> Vec<(&'static str, Vec<u8>, &'static str)> {
    let text = |frontmatter: &str| format!("---\n{frontmatter}---\nBody.\n").into_bytes();
    vec![
        ("undeclared.md", text("id: U-1\nstate: a\nmood: calm\n"), "\"mood\""),
        ("mistyped.md", text("id: U-2\nstate: a\npages: many\n"), "\"pages\""),
        ("unrequired.md", text("id: U-3\n"), "\"state\""),
        ("anonymous.md", text("state: a\n"), "\"id\""),
        ("broken.md", b"---\nid: [\n---\n".to_vec(), "YAML"),
        ("latin.md", b"---\nid: U-4\nstate: a\n---\ncaf\xe9\n".to_vec(), "UTF-8"),
        ("twin.md", text("id: book-001\nstate: a\n"), "same id"),
    ]
}

#[tokio::test]
async fn each_note_that_does_not_fit_is_reported_and_left_as_it_is_and_does_not_stop_the_others() -> Result<(), BoxError>
{
    for (name, bytes, reason) in unfit() {
        let vault = two_books()?;
        let server = server(&vault)?;
        let path = format!("memory/reading/{name}");
        std::fs::write(vault.path(&path), &bytes)?;

        let body = ok_with_warnings(&server, "base_record_create", book("next")).await?;

        let warnings = body["warnings"].to_string();
        assert!(warnings.contains("records/note-unfit"), "{name}: {warnings}");
        assert!(warnings.contains(&path), "{name}: {warnings}");
        assert!(warnings.contains(&reason.replace('"', "\\\"")), "{name}: {warnings}");
        assert_eq!(std::fs::read(vault.path(&path))?, bytes, "{name}");
        let held = held(&vault)?;
        assert!(!held.contains(&path), "{name}: {held:?}");
        assert!(held.iter().any(|other| other == TWO), "{name}: {held:?}");
    }
    Ok(())
}

/// The structured result of a call that must succeed, whatever it warns of.
async fn ok_with_warnings(
    server: &contextos_mcp::ContextOsServer,
    name: &'static str,
    arguments: Value,
) -> Result<Value, BoxError> {
    let result = support::record_vault::call(server, name, arguments).await?;
    let body = result.structured_content.unwrap_or(Value::Null);
    assert_eq!(result.is_error, Some(false), "{name}: {body}");
    Ok(body)
}

#[tokio::test]
async fn all_the_unfit_notes_together_are_kept_out_and_the_good_ones_are_copied() -> Result<(), BoxError> {
    let vault = two_books()?;
    for (name, bytes, _) in unfit() {
        std::fs::write(vault.path(&format!("memory/reading/{name}")), bytes)?;
    }

    drop(server(&vault)?);

    // Both notes that share an id are kept out, since neither can be told to be the right one.
    assert_eq!(held(&vault)?, [TWO]);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn a_note_that_is_a_link_is_not_copied() -> Result<(), BoxError> {
    let vault = two_books()?;
    vault.put("elsewhere/target.md", &written("BOOK-009", "next"))?;
    std::os::unix::fs::symlink(
        vault.path("elsewhere/target.md"),
        vault.path("memory/reading/linked.md"),
    )?;

    drop(server(&vault)?);

    assert_eq!(held(&vault)?, [ONE, TWO]);
    Ok(())
}

#[tokio::test]
async fn a_report_from_the_start_is_given_at_the_next_write() -> Result<(), BoxError> {
    let vault = two_books()?;
    vault.put("memory/reading/loose.md", "No frontmatter.\n")?;
    let server = server(&vault)?;

    let codes = warned(
        &server,
        "frontmatter_update",
        json!({"path": ONE, "patch": {"pages": 3}}),
        "memory/reading/loose.md",
    )
    .await?;

    assert_eq!(codes, ["records/note-unfit"]);
    Ok(())
}

#[tokio::test]
async fn a_lost_copy_is_built_again_and_one_whose_columns_changed_is_replaced() -> Result<(), BoxError> {
    let vault = two_books()?;
    drop(server(&vault)?);
    let id = base_id(&vault)?;

    std::fs::remove_file(vault.database())?;
    drop(server(&vault)?);
    assert_eq!(base_id(&vault)?, id);
    assert_copied(&vault, &[ONE, TWO])?;

    vault.put(
        "templates/reading.md",
        &TEMPLATE.replace("authors: {type: list}", "authors: {type: text}"),
    )?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", book("next")).await?;
    let register = vault.register()?;
    assert_eq!(register[0].role, BaseRole::Copy);
    assert!(register[0].holds_records);
    Ok(())
}

#[tokio::test]
async fn a_promotion_after_a_copy_was_emptied_for_new_columns_never_gives_a_key_out_again() -> Result<(), BoxError> {
    let vault = two_books()?;
    let first = server(&vault)?;
    for _ in 0..3 {
        ok(&first, "base_record_create", book("next")).await?;
    }
    for number in 3..=5 {
        let path = format!("memory/reading/book-00{number}.md");
        ok(&first, "fs_delete_file", json!({"path": path, "hard": true})).await?;
    }
    assert_eq!(last_key(&vault)?, 5);
    drop(first);

    vault.put(
        "templates/reading.md",
        &TEMPLATE.replace("authors: {type: list}", "authors: {type: text}"),
    )?;
    drop(server(&vault)?);
    promote(&vault, "none")?;
    let promoted = server(&vault)?;
    let created = ok(&promoted, "base_record_create", book("next")).await?;

    assert_eq!(role(&vault)?, BaseRole::Primary);
    assert_eq!(created["key"], json!("BOOK-006"));
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn a_copy_that_cannot_be_kept_is_a_warning_on_a_write_that_stands() -> Result<(), BoxError> {
    use std::os::unix::fs::PermissionsExt;

    let vault = two_books()?;
    let server = server(&vault)?;
    let records = vault.sqlite.path().to_path_buf();
    let file = vault.database();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400))?;
    std::fs::set_permissions(&records, std::fs::Permissions::from_mode(0o500))?;

    let body = ok_with_warnings(
        &server,
        "frontmatter_update",
        json!({"path": ONE, "patch": {"pages": 30}}),
    )
    .await;
    std::fs::set_permissions(&records, std::fs::Permissions::from_mode(0o700))?;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;

    let warnings = body?["warnings"].to_string();
    assert!(warnings.contains("records/copy-failed"), "{warnings}");
    assert!(vault.file(ONE)?.contains("pages: 30"));
    ok(
        &server,
        "frontmatter_update",
        json!({"path": ONE, "patch": {"pages": 31}}),
    )
    .await?;
    assert_copied(&vault, &[ONE, TWO])?;
    Ok(())
}

#[tokio::test]
async fn a_copy_that_cannot_be_declared_leaves_the_notes_as_they_were() -> Result<(), BoxError> {
    let vault = two_books()?;
    declare(&vault, "[[templates/reading]]", "[[templates/absent]]")?;
    let server = server(&vault)?;

    assert_eq!(read(&server, ONE).await?, vault.file(ONE)?);
    let body = ok_with_warnings(
        &server,
        "frontmatter_update",
        json!({"path": ONE, "patch": {"pages": 3}}),
    )
    .await?;

    let warnings = body["warnings"].to_string();
    assert!(warnings.contains("records/copy-failed"), "{warnings}");
    assert!(warnings.contains("format/series-template"), "{warnings}");
    assert!(!vault.database().exists());
    Ok(())
}

#[tokio::test]
async fn a_base_of_notes_without_a_secondary_has_no_database_and_an_untouched_sidecar() -> Result<(), BoxError> {
    let vault = holding(
        "template: '[[templates/reading]]'\n",
        1,
        &[(ONE, &written("BOOK-001", "next"))],
    )?;
    let server = server(&vault)?;

    let created = ok(&server, "base_record_create", book("next")).await?;
    ok(
        &server,
        "frontmatter_update",
        json!({"path": ONE, "patch": {"mood": "calm"}}),
    )
    .await?;

    assert_eq!(created["key"], json!("BOOK-002"));
    assert!(!vault.database().exists());
    assert!(!vault.file(SIDECAR)?.contains("database"));
    Ok(())
}

#[tokio::test]
async fn a_copy_that_cannot_be_read_is_reported_and_not_emptied() -> Result<(), BoxError> {
    let vault = two_books()?;
    let server = server(&vault)?;
    let database = rusqlite::Connection::open(vault.database())?;
    // A column name that is not text fails the read without saying anything about the template.
    database.execute(
        "INSERT INTO columns (base, name, type) VALUES (1, CAST(x'ff' AS TEXT), 'text')",
        [],
    )?;

    let body = ok_with_warnings(&server, "base_record_create", book("next")).await?;

    assert!(body["warnings"].to_string().contains("records/copy-failed"), "{body}");
    let records: i64 = database.query_row("SELECT count(*) FROM records_1", [], |row| row.get(0))?;
    assert_eq!(records, 2, "the copy was emptied");
    Ok(())
}
