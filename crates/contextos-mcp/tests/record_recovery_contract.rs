//! Rebuilding a lost record database from its base's notes, which `doctor_resolve` does only when the call names the
//! base. Nothing else starts it, and a database that can be read is never replaced.

mod support;

use std::path::PathBuf;

use contextos_mcp::{ContextOsServer, resolve_for_cli};
use serde_json::{Value, json};
use support::record_lost::{
    BASE, FIRST, GARBAGE, SECOND, books, damage, database_path, files, findings, lose, noted, rebuild, rebuilt,
    record_state, resolve, text,
};
use support::record_notes::{WITHOUT_NOTES, read, server};
use support::record_vault::{BoxError, READING_BASE, RecordVault, book, call, note, ok, refused};

async fn assert_lost(server: &ContextOsServer, code: &str) -> Result<(), BoxError> {
    assert_eq!(
        refused(server, "fs_read_text_file", json!({"path": FIRST})).await?,
        code
    );
    assert_eq!(refused(server, "base_record_create", book("next")).await?, code);
    Ok(())
}

/// The names of the files in the records folder.
fn kept(vault: &RecordVault) -> Result<Vec<PathBuf>, BoxError> {
    let mut found = vault.databases()?;
    found.sort();
    Ok(found)
}

#[tokio::test]
async fn a_preview_says_what_would_happen_and_writes_nothing() -> Result<(), BoxError> {
    let vault = noted().await?;
    let server = server(&vault)?;
    damage(&vault)?;
    let before = (files(vault.vault.path())?, record_state(&vault)?);

    let outcomes = rebuild(&server, true).await?;

    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    assert_eq!(outcomes[0]["resolved"], json!(false));
    assert_eq!(outcomes[0]["kind"], json!("record_database_damaged"));
    let message = text(&outcomes[0], "message");
    assert!(
        message.contains("would rebuild") && message.contains("2 notes"),
        "{message}"
    );
    assert_eq!((files(vault.vault.path())?, record_state(&vault)?), before);
    Ok(())
}

#[tokio::test]
async fn a_missing_database_is_rebuilt_from_the_notes_with_its_counters() -> Result<(), BoxError> {
    let vault = noted().await?;
    let server = server(&vault)?;
    let texts = [read(&server, FIRST).await?, read(&server, SECOND).await?];
    lose(&vault)?;
    assert_lost(&server, "records/database-missing").await?;
    let notes = files(vault.vault.path())?;

    let (resolved, message) = rebuilt(&server).await?;

    assert!(resolved, "{message}");
    assert!(message.contains("2 notes") && message.contains("lost"), "{message}");
    assert_eq!(read(&server, FIRST).await?, texts[0]);
    assert_eq!(read(&server, SECOND).await?, texts[1]);
    for (path, bytes) in notes {
        if path.extension().is_some_and(|extension| extension == "md") && path.to_string_lossy().contains("book-") {
            assert_eq!(std::fs::read(&path)?, bytes, "{}", path.display());
        }
    }
    assert_eq!(kept(&vault)?, [database_path(&vault)?]);
    assert_eq!(findings(&server).await?[0]["kind"], json!("record_databases"));
    let created = ok(&server, "base_record_create", book("next")).await?;
    assert_eq!(created["key"], json!("BOOK-003"));
    Ok(())
}

#[tokio::test]
async fn the_counter_is_at_least_the_sidecars_and_the_highest_key_in_use() -> Result<(), BoxError> {
    for (counter, note_id, next) in [(9, None, "BOOK-010"), (0, Some("BOOK-020"), "BOOK-021")] {
        let vault = noted().await?;
        lose(&vault)?;
        let sidecar = vault.file("memory/reading.md")?;
        vault.put(
            "memory/reading.md",
            &sidecar.replace("BOOK: 0", &format!("BOOK: {counter}")),
        )?;
        if let Some(id) = note_id {
            vault.put("memory/reading/added.md", &note(id, "next"))?;
        }
        let server = server(&vault)?;

        let (resolved, message) = rebuilt(&server).await?;

        assert!(resolved, "{message}");
        assert_eq!(
            ok(&server, "base_record_create", book("next")).await?["key"],
            json!(next)
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_damaged_database_and_its_journals_are_renamed_aside_and_kept() -> Result<(), BoxError> {
    let vault = noted().await?;
    let file = database_path(&vault)?;
    damage(&vault)?;
    let sibling = |suffix: &str| PathBuf::from(format!("{}{suffix}", file.display()));
    // A journal whose header is zeroed is one SQLite does not play back.
    let journals = [("-journal", vec![0_u8; 32]), ("-wal", b"wal bytes".to_vec())];
    for (suffix, bytes) in &journals {
        std::fs::write(sibling(suffix), bytes)?;
    }
    let server = server(&vault)?;

    let (resolved, message) = rebuilt(&server).await?;

    assert!(resolved, "{message}");
    let aside: Vec<PathBuf> = kept(&vault)?.into_iter().filter(|path| *path != file).collect();
    assert_eq!(aside.len(), 3, "{aside:?}");
    for bytes in [GARBAGE.to_vec(), journals[0].1.clone(), journals[1].1.clone()] {
        let holder = aside
            .iter()
            .find(|path| std::fs::read(path).is_ok_and(|held| held == bytes))
            .ok_or_else(|| format!("nothing keeps {bytes:?} in {aside:?}"))?;
        assert!(message.contains(&holder.display().to_string()), "{message}");
    }
    assert!(!sibling("-journal").exists() && !sibling("-wal").exists());
    read(&server, FIRST).await?;
    Ok(())
}

#[tokio::test]
async fn a_journal_left_beside_a_missing_database_is_moved_aside_first() -> Result<(), BoxError> {
    let vault = noted().await?;
    let file = database_path(&vault)?;
    lose(&vault)?;
    let journal = PathBuf::from(format!("{}-journal", file.display()));
    std::fs::write(&journal, b"left behind by the lost database")?;
    let server = server(&vault)?;

    let (resolved, message) = rebuilt(&server).await?;

    assert!(resolved, "{message}");
    assert!(!journal.exists());
    assert_eq!(kept(&vault)?.len(), 2);
    read(&server, FIRST).await?;
    Ok(())
}

/// Asserts that naming the base is refused with `code`, that nothing changes, and that the preview says the same.
async fn assert_refused(vault: &RecordVault, server: &ContextOsServer, code: &str) -> Result<(), BoxError> {
    let before = (files(vault.vault.path())?, record_state(vault)?);
    for dry_run in [true, false] {
        let outcomes = rebuild(server, dry_run).await?;
        assert_eq!(outcomes.len(), 1, "{outcomes:?}");
        assert_eq!(outcomes[0]["resolved"], json!(false), "{outcomes:?}");
        let message = text(&outcomes[0], "message");
        assert!(message.contains(code), "{code}: {message}");
        assert!(!message.contains("would rebuild"), "{message}");
    }
    assert_eq!(files(vault.vault.path())?, before.0, "the vault changed");
    assert_eq!(record_state(vault)?, before.1, "the state changed");
    Ok(())
}

#[tokio::test]
async fn a_database_that_can_be_read_is_never_rebuilt() -> Result<(), BoxError> {
    let vault = noted().await?;
    let server = server(&vault)?;

    assert_refused(&vault, &server, "records/database-not-lost").await
}

#[tokio::test]
async fn a_locked_database_is_never_rebuilt() -> Result<(), BoxError> {
    let vault = noted().await?;
    let server = server(&vault)?;
    let holder = rusqlite::Connection::open(database_path(&vault)?)?;
    holder.execute_batch("BEGIN EXCLUSIVE")?;

    let outcomes = rebuild(&server, false).await?;

    assert!(
        text(&outcomes[0], "message").contains("records/database-busy"),
        "{outcomes:?}"
    );
    assert_eq!(outcomes[0]["resolved"], json!(false));
    holder.execute_batch("ROLLBACK")?;
    drop(holder);
    assert_eq!(kept(&vault)?, [database_path(&vault)?]);
    read(&server, FIRST).await?;
    Ok(())
}

#[tokio::test]
async fn a_database_of_another_layout_or_an_empty_file_is_never_rebuilt() -> Result<(), BoxError> {
    let vault = noted().await?;
    rusqlite::Connection::open(database_path(&vault)?)?.pragma_update(None, "user_version", 99)?;
    assert_refused(&vault, &server(&vault)?, "records/database-incompatible").await?;

    std::fs::write(database_path(&vault)?, b"")?;
    assert_refused(&vault, &server(&vault)?, "records/database-incompatible").await
}

#[cfg(unix)]
#[tokio::test]
async fn a_database_without_read_permission_is_never_rebuilt() -> Result<(), BoxError> {
    use std::os::unix::fs::PermissionsExt;
    let vault = noted().await?;
    let server = server(&vault)?;
    let file = database_path(&vault)?;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000))?;
    if std::fs::File::open(&file).is_ok() {
        return Ok(());
    }

    let outcomes = rebuild(&server, false).await;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;

    let outcomes = outcomes?;
    assert!(
        text(&outcomes[0], "message").contains("records/storage"),
        "{outcomes:?}"
    );
    assert_eq!(outcomes[0]["resolved"], json!(false));
    assert_eq!(kept(&vault)?, [file]);
    Ok(())
}

#[tokio::test]
async fn one_unfit_note_stops_the_rebuild_with_nothing_changed() -> Result<(), BoxError> {
    let vault = noted().await?;
    damage(&vault)?;
    vault.put("memory/reading/loose.md", "No frontmatter.\n")?;

    assert_refused(&vault, &server(&vault)?, "records/import-incomplete").await
}

#[tokio::test]
async fn with_no_notes_there_is_nothing_to_rebuild_from() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    lose(&vault)?;

    assert_refused(&vault, &server(&vault)?, "records/rebuild-no-notes").await
}

#[tokio::test]
async fn a_copy_of_a_base_with_a_lost_database_is_not_rebuilt() -> Result<(), BoxError> {
    let vault = noted().await?;
    vault.put(
        "copy/reading.base",
        &READING_BASE.replace("memory/reading", "copy/reading"),
    )?;
    vault.put("copy/reading.md", &vault.file("memory/reading.md")?)?;
    lose(&vault)?;

    assert_refused(&vault, &server(&vault)?, "records/database-shared").await
}

#[tokio::test]
async fn a_base_that_keeps_its_records_in_notes_is_refused_and_nothing_else_is_resolved() -> Result<(), BoxError> {
    let vault = RecordVault::empty()?;
    vault.put(BASE, READING_BASE)?;
    vault.put("memory/stale/note.md", "# A folder with no index\n")?;

    assert_refused(&vault, &server(&vault)?, "records/not-in-database").await?;
    assert!(!vault.path("memory/stale/index.md").exists());
    Ok(())
}

#[tokio::test]
async fn a_second_server_that_runs_throughout_uses_the_rebuilt_database() -> Result<(), BoxError> {
    let vault = noted().await?;
    let first = server(&vault)?;
    let second = server(&vault)?;
    read(&second, FIRST).await?;
    damage(&vault)?;
    assert_lost(&second, "records/database-damaged").await?;

    let (resolved, message) = rebuilt(&first).await?;

    assert!(resolved, "{message}");
    read(&second, FIRST).await?;
    let created = ok(&second, "base_record_create", book("next")).await?;
    assert_eq!(created["key"], json!("BOOK-003"));
    read(&first, "memory/reading/book-003.md").await?;
    Ok(())
}

async fn attempt(server: &ContextOsServer, name: &'static str, arguments: Value) -> Result<(), BoxError> {
    // Whether each succeeds or is refused is beside the point: none may bring the database back.
    let _ = call(server, name, arguments).await?;
    Ok(())
}

#[tokio::test]
async fn nothing_but_naming_the_base_brings_a_lost_database_back() -> Result<(), BoxError> {
    for damaged in [false, true] {
        let vault = noted().await?;
        if damaged {
            damage(&vault)?;
        } else {
            lose(&vault)?;
        }
        let database = database_path(&vault)?;
        let unchanged = || {
            if damaged {
                std::fs::read(&database).is_ok_and(|held| held == GARBAGE)
            } else {
                !database.exists()
            }
        };

        // A server's start.
        let server = server(&vault)?;
        assert!(unchanged(), "start");
        for (name, arguments) in [
            ("fs_read_text_file", json!({"path": FIRST})),
            ("fs_list_directory", json!({"path": "memory/reading"})),
            ("base_query", json!({"path": BASE})),
            ("base_record_create", book("next")),
            (
                "fs_write_file",
                json!({"path": FIRST, "content": note("BOOK-001", "a"), "force": true}),
            ),
            ("frontmatter_update", json!({"path": FIRST, "patch": {"pages": 3}})),
            ("fs_delete_file", json!({"path": FIRST})),
            (
                "fs_write_file",
                json!({"path": "memory/other.md", "content": "# Other\n"}),
            ),
            ("vault_index_rebuild", json!({"path": "."})),
            ("query_index_rebuild", json!({})),
            ("doctor", json!({})),
            ("doctor", json!({"path": BASE})),
            ("doctor_resolve", json!({})),
            ("doctor_resolve", json!({"dry_run": true})),
            ("doctor_resolve", json!({"path": "."})),
            ("doctor_resolve", json!({"path": "memory/reading"})),
            ("doctor_resolve", json!({"path": "memory/reading.md"})),
        ] {
            attempt(&server, name, arguments).await?;
            assert!(unchanged(), "{name}");
        }
        resolve_for_cli(RecordVault::config(vault.vault.path(), vault.state.path())?).await?;
        assert!(unchanged(), "contextos doctor --resolve");
        assert_eq!(kept(&vault)?.len(), usize::from(damaged));
    }
    Ok(())
}

#[tokio::test]
async fn resolving_every_finding_reports_no_rebuild() -> Result<(), BoxError> {
    let vault = noted().await?;
    lose(&vault)?;
    let server = server(&vault)?;

    for dry_run in [true, false] {
        let outcomes = resolve(&server, json!({"dry_run": dry_run})).await?;
        assert!(
            outcomes
                .iter()
                .all(|outcome| !text(outcome, "kind").starts_with("record_database")),
            "{outcomes:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_build_left_unfinished_changes_nothing_and_is_started_again() -> Result<(), BoxError> {
    let vault = noted().await?;
    lose(&vault)?;
    let id = vault.database_id("memory/reading.md")?;
    let staging = vault.state.path().join("rebuild/records");
    std::fs::create_dir_all(&staging)?;
    for name in [
        format!("{id}.sqlite"),
        format!("{id}.sqlite-journal"),
        format!("{id}.new"),
    ] {
        std::fs::write(staging.join(name), b"half made")?;
    }
    let server = server(&vault)?;
    assert_lost(&server, "records/database-missing").await?;

    let (resolved, message) = rebuilt(&server).await?;

    assert!(resolved, "{message}");
    read(&server, SECOND).await?;
    Ok(())
}

#[tokio::test]
async fn a_rebuild_that_cannot_be_built_leaves_the_damaged_database_in_place() -> Result<(), BoxError> {
    let vault = noted().await?;
    damage(&vault)?;
    std::fs::write(vault.state.path().join("rebuild"), b"in the way")?;
    let server = server(&vault)?;

    let (resolved, message) = rebuilt(&server).await?;

    assert!(!resolved, "{message}");
    assert_eq!(std::fs::read(database_path(&vault)?)?, GARBAGE);
    assert_eq!(kept(&vault)?, [database_path(&vault)?]);
    assert_lost(&server, "records/database-damaged").await?;
    Ok(())
}

#[tokio::test]
async fn a_rebuild_is_logged_and_what_it_took_from_the_notes_is_searched() -> Result<(), BoxError> {
    let vault = noted().await?;
    let server = server(&vault)?;
    let query = json!({"query": "zanzibar"});
    assert_eq!(ok(&server, "query_text", query.clone()).await?["hits"], json!([]));
    lose(&vault)?;
    let edited = vault.file(FIRST)? + "\nzanzibar\n";
    vault.put(FIRST, &edited)?;
    assert!(!log_of(&vault)?.contains("doctor_resolve"));

    let (resolved, message) = rebuilt(&server).await?;

    assert!(resolved, "{message}");
    let log = log_of(&vault)?;
    let entries = log
        .lines()
        .filter(|line| line.contains("Rebuilt a record database"))
        .count();
    assert_eq!(entries, 1, "{log}");
    assert!(
        log.contains("doctor_resolve") && log.contains("memory/reading.base"),
        "{log}"
    );
    let found = ok(&server, "query_text", query).await?;
    assert!(found.to_string().contains(FIRST), "{found}");
    Ok(())
}

/// Everything in the operation log.
fn log_of(vault: &RecordVault) -> Result<String, BoxError> {
    Ok(files(&vault.path("memory/log"))?
        .into_values()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .collect())
}
