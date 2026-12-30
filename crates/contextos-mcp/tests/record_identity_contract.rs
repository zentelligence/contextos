//! A base keeps its records however its files are renamed: the id in its sidecar says which row of the vault's
//! database is its own, a copy of the two is refused, and a sidecar left behind by a rename refuses the folder rather than let it pass for a
//! folder of notes.

mod support;

use contextos_mcp::{ContextOsServer, ModuleRegistry, ServerBuildConfig, ServerClock};
use contextos_records::{BaseId, NewBaseId};
use serde_json::json;
use support::record_notes::{NOTES, read, server};
use support::record_vault::{BoxError, RecordVault, SQLITE, book, note, ok, refused, sidecar};
use time::macros::datetime;

const FIRST: &str = "memory/reading/book-001.md";
const SECOND: &str = "memory/reading/book-002.md";

/// A vault whose reading base holds one record, with the server that wrote it.
async fn one_book() -> Result<(RecordVault, ContextOsServer), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", book("next")).await?;
    Ok((vault, server))
}

fn book_in(base: &str) -> serde_json::Value {
    let mut book = book("next");
    book["path"] = json!(base);
    book
}

/// Renames the reading base and its sidecar together, as anything outside the server would.
fn rename_both(vault: &RecordVault) -> Result<(), BoxError> {
    vault.rename("memory/reading.base", "memory/books.base")?;
    vault.rename("memory/reading.md", "memory/books.md")
}

/// Copies the reading base and its sidecar.
fn copy_both(vault: &RecordVault, from: &str, to: &str) -> Result<(), BoxError> {
    vault.put(&format!("{to}.base"), &vault.file(&format!("{from}.base"))?)?;
    vault.put(&format!("{to}.md"), &vault.file(&format!("{from}.md"))?)
}

async fn assert_copied(server: &ContextOsServer, base: &str) -> Result<(), BoxError> {
    assert_eq!(
        refused(server, "base_record_create", book_in(base)).await?,
        "records/base-copied"
    );
    assert_eq!(
        refused(server, "base_query", json!({"path": base})).await?,
        "records/base-copied"
    );
    Ok(())
}

#[tokio::test]
async fn a_base_renamed_with_its_sidecar_reads_at_once_and_is_claimed_at_the_next_write() -> Result<(), BoxError> {
    let (vault, first) = one_book().await?;
    let id = vault.base_id("memory/reading.md")?;
    let second = server(&vault)?;
    ok(&second, "fs_read_text_file", json!({"path": FIRST})).await?;

    rename_both(&vault)?;

    // A server that was running, and one started afterwards.
    for server in [&second, &server(&vault)?] {
        ok(server, "fs_read_text_file", json!({"path": FIRST})).await?;
        let view = ok(server, "base_query", json!({"path": "memory/books.base"})).await?;
        assert!(view.to_string().contains("BOOK-001"), "{view}");
    }
    let created = ok(&second, "base_record_create", book_in("memory/books.base")).await?;
    assert_eq!(created["key"], json!("BOOK-002"));
    assert_eq!(vault.base_id("memory/books.md")?, id);
    assert_eq!(vault.register()?.len(), 1);
    assert!(!vault.path(SECOND).exists(), "nothing was written as a note");
    ok(&first, "fs_read_text_file", json!({"path": SECOND})).await?;

    // Once claimed, the old name is what a copy would be.
    copy_both(&vault, "memory/books", "memory/reading")?;
    let restarted = server(&vault)?;
    assert_copied(&restarted, "memory/reading.base").await?;
    ok(&restarted, "base_record_create", book_in("memory/books.base")).await?;
    Ok(())
}

#[tokio::test]
async fn a_folder_holding_a_base_and_its_sidecar_may_be_renamed_outside_the_server() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    vault.put("bases/reading.base", &vault.file("memory/reading.base")?)?;
    vault.put("bases/reading.md", &vault.file("memory/reading.md")?)?;
    std::fs::remove_file(vault.path("memory/reading.base"))?;
    std::fs::remove_file(vault.path("memory/reading.md"))?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", book_in("bases/reading.base")).await?;

    vault.rename("bases", "config/bases")?;

    ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
    let created = ok(&server, "base_record_create", book_in("config/bases/reading.base")).await?;
    assert_eq!(created["key"], json!("BOOK-002"));
    assert_eq!(vault.register()?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_base_left_registered_but_unstamped_takes_its_records_up_again_by_its_path() -> Result<(), BoxError> {
    let (vault, _) = one_book().await?;
    let id = vault.base_id("memory/reading.md")?;
    let stamped = vault.file("memory/reading.md")?;
    let unstamped = stamped.replace(&format!("base_id: {id}\n"), "");
    let unstamped = unstamped.replace(&format!("base_id: '{id}'\n"), "");
    assert_ne!(stamped, unstamped);
    vault.put("memory/reading.md", &unstamped)?;
    let server = server(&vault)?;

    ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
    let created = ok(&server, "base_record_create", book("next")).await?;

    assert_eq!(created["key"], json!("BOOK-002"));
    assert_eq!(vault.base_id("memory/reading.md")?, id);
    assert_eq!(vault.register()?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_unstamped_base_moved_by_a_tool_keeps_its_records() -> Result<(), BoxError> {
    let (vault, _) = one_book().await?;
    let id = vault.base_id("memory/reading.md")?;
    vault.put("memory/reading.md", &sidecar(0, SQLITE))?;
    let server = server(&vault)?;

    ok(
        &server,
        "fs_move_file",
        json!({"source": "memory/reading.base", "destination": "memory/books.base"}),
    )
    .await?;

    assert_eq!(vault.register()?.len(), 1);
    assert_eq!(vault.register()?[0].path, "memory/books.base");
    ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
    let created = ok(&server, "base_record_create", book_in("memory/books.base")).await?;
    assert_eq!(created["key"], json!("BOOK-002"));
    assert_eq!(vault.base_id("memory/books.md")?, id);
    Ok(())
}

#[tokio::test]
async fn the_records_of_a_renamed_base_are_not_given_to_a_new_base_at_its_old_name() -> Result<(), BoxError> {
    let (vault, server) = one_book().await?;
    let id = vault.base_id("memory/reading.md")?;
    let definition = vault.file("memory/reading.base")?;
    let sidecar = support::record_vault::sidecar(0, support::record_vault::SQLITE);
    rename_both(&vault)?;
    // A new base takes the old name, over another folder, before the renamed one has been written to.
    vault.put(
        "memory/reading.base",
        &definition.replace("memory/reading", "memory/films"),
    )?;
    vault.put("memory/reading.md", &sidecar)?;

    let created = ok(&server, "base_record_create", book("next")).await?;

    assert_eq!(created["key"], json!("BOOK-001"));
    let register = vault.register()?;
    let rows: Vec<(&str, bool)> = register.iter().map(|row| (row.path.as_str(), row.id == id)).collect();
    // The renamed base is recorded where it is now, and the new one has a row of its own.
    assert_eq!(rows, [("memory/books.base", true), ("memory/reading.base", false)]);
    ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
    Ok(())
}

#[tokio::test]
async fn an_id_that_is_not_plain_is_refused_and_never_used_as_a_path() -> Result<(), BoxError> {
    for hostile in [
        "'../../escape'",
        "/tmp/escape",
        "0123456789ABCDEF0123456789ABCDEF",
        "''",
        "42",
        "[a]",
    ] {
        let vault = RecordVault::declared(&format!("base_id: {hostile}\n{}", support::record_vault::SQLITE))?;
        let server = server(&vault)?;
        for (tool, arguments) in [
            ("base_record_create", book("next")),
            ("fs_read_text_file", json!({"path": FIRST})),
            (
                "fs_write_file",
                json!({"path": FIRST, "content": note("BOOK-001", "a")}),
            ),
        ] {
            assert_eq!(
                refused(&server, tool, arguments).await?,
                "records/invalid-base-id",
                "{tool} {hostile}"
            );
        }
        ok(
            &server,
            "fs_write_file",
            json!({"path": "memory/aside.md", "content": "Aside.\n"}),
        )
        .await?;
        assert!(!vault.database().exists());
        assert!(!vault.path(FIRST).exists());
        assert_eq!(
            std::fs::read_dir(vault.state.path())?
                .filter_map(Result::ok)
                .filter(|entry| { entry.file_name().to_string_lossy().contains("escape") })
                .count(),
            0
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_copy_of_a_base_and_its_sidecar_is_refused_and_the_original_keeps_working() -> Result<(), BoxError> {
    let (vault, running) = one_book().await?;

    copy_both(&vault, "memory/reading", "memory/copy")?;

    for server in [running, server(&vault)?] {
        assert_copied(&server, "memory/copy.base").await?;
        ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
        ok(&server, "base_record_create", book("next")).await?;
        ok(&server, "base_query", json!({"path": "memory/reading.base"})).await?;
        ok(&server, "fs_list_directory", json!({"path": "memory/reading"})).await?;
        ok(
            &server,
            "fs_search_files",
            json!({"path": ".", "pattern": "**/book-*.md"}),
        )
        .await?;
    }
    // Removing the copy, which holds nothing of its own, is allowed.
    let server = server(&vault)?;
    ok(
        &server,
        "fs_delete_file",
        json!({"path": "memory/copy.base", "hard": true}),
    )
    .await?;
    ok(
        &server,
        "fs_delete_file",
        json!({"path": "memory/copy.md", "hard": true}),
    )
    .await?;
    ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
    assert_eq!(vault.register()?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn two_copies_of_a_base_that_was_renamed_are_both_refused_until_one_is_removed() -> Result<(), BoxError> {
    let (vault, _) = one_book().await?;
    rename_both(&vault)?;
    copy_both(&vault, "memory/books", "memory/copy")?;
    let server = server(&vault)?;

    assert_copied(&server, "memory/books.base").await?;
    assert_copied(&server, "memory/copy.base").await?;
    assert_eq!(
        refused(&server, "fs_read_text_file", json!({"path": FIRST})).await?,
        "records/base-copied"
    );
    ok(
        &server,
        "fs_delete_file",
        json!({"path": "memory/copy.base", "hard": true}),
    )
    .await?;

    ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
    ok(&server, "base_record_create", book_in("memory/books.base")).await?;
    Ok(())
}

#[tokio::test]
async fn a_base_renamed_without_its_sidecar_refuses_its_folder_until_the_sidecar_follows() -> Result<(), BoxError> {
    let (vault, running) = one_book().await?;

    vault.rename("memory/reading.base", "memory/books.base")?;

    for server in [running, server(&vault)?] {
        for (tool, arguments) in [
            ("fs_read_text_file", json!({"path": FIRST})),
            (
                "fs_write_file",
                json!({"path": SECOND, "content": note("BOOK-002", "a")}),
            ),
            ("fs_list_directory", json!({"path": "memory/reading"})),
            ("base_query", json!({"path": "memory/books.base"})),
        ] {
            assert_eq!(
                refused(&server, tool, arguments).await?,
                "records/sidecar-stranded",
                "{tool}"
            );
        }
        assert!(!vault.path(SECOND).exists(), "nothing was written as a note");
        for (tool, arguments) in [
            ("fs_delete_file", json!({"path": "memory/reading.md", "hard": true})),
            (
                "fs_move_file",
                json!({"source": "memory/reading.md", "destination": "memory/elsewhere.md"}),
            ),
        ] {
            let code = refused(&server, tool, arguments).await?;
            assert!(code.starts_with("records/sidecar-"), "{tool}: {code}");
        }
    }

    // The remedy is within the tools' reach.
    let server = server(&vault)?;
    ok(
        &server,
        "fs_move_file",
        json!({"source": "memory/reading.md", "destination": "memory/books.md"}),
    )
    .await?;
    ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
    let created = ok(&server, "base_record_create", book_in("memory/books.base")).await?;
    assert_eq!(created["key"], json!("BOOK-002"));
    Ok(())
}

#[tokio::test]
async fn a_base_renamed_with_generated_notes_keeps_writing_them() -> Result<(), BoxError> {
    let vault = RecordVault::declared(NOTES)?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", book("next")).await?;

    rename_both(&vault)?;
    ok(
        &server,
        "frontmatter_update",
        json!({"path": FIRST, "patch": {"pages": 12}}),
    )
    .await?;
    ok(&server, "base_record_create", book_in("memory/books.base")).await?;

    assert_eq!(vault.file(FIRST)?, read(&server, FIRST).await?);
    assert_eq!(vault.file(SECOND)?, read(&server, SECOND).await?);
    ok(&server, "fs_delete_file", json!({"path": FIRST, "hard": true})).await?;
    assert!(!vault.path(FIRST).exists());
    Ok(())
}

#[tokio::test]
async fn a_base_id_comes_from_its_base_and_the_moment_it_was_registered() -> Result<(), BoxError> {
    let at = datetime!(2026-12-29 10:00 +11);
    for _ in 0..2 {
        let vault = RecordVault::sqlite()?;
        let config = vault.configured()?;
        let server = ContextOsServer::with_clock(
            ServerBuildConfig {
                config,
                modules: ModuleRegistry::default(),
            },
            ServerClock::from(move || at),
        )?;

        ok(&server, "base_record_create", book("next")).await?;

        let expected = BaseId::from(NewBaseId {
            base: "memory/reading.base",
            at,
        });
        assert_eq!(vault.base_id("memory/reading.md")?, expected.as_ref());
    }
    Ok(())
}

#[tokio::test]
async fn a_sidecar_renamed_without_its_base_refuses_the_folder() -> Result<(), BoxError> {
    let (vault, running) = one_book().await?;

    vault.rename("memory/reading.md", "memory/books.md")?;

    for server in [running, server(&vault)?] {
        let write = json!({"path": SECOND, "content": note("BOOK-002", "a")});
        assert_eq!(
            refused(&server, "fs_write_file", write).await?,
            "records/sidecar-stranded"
        );
        assert!(!vault.path(SECOND).exists(), "nothing was written as a note");
    }
    Ok(())
}

#[tokio::test]
async fn a_base_whose_sidecar_no_longer_declares_sqlite_does_not_lose_its_records() -> Result<(), BoxError> {
    for replacement in [None, Some(sidecar(0, ""))] {
        let (vault, running) = one_book().await?;
        match &replacement {
            None => std::fs::remove_file(vault.path("memory/reading.md"))?,
            Some(text) => vault.put("memory/reading.md", text)?,
        }

        for server in [running, server(&vault)?] {
            for (tool, arguments) in [
                ("fs_read_text_file", json!({"path": FIRST})),
                (
                    "fs_write_file",
                    json!({"path": SECOND, "content": note("BOOK-002", "a")}),
                ),
                ("fs_list_directory", json!({"path": "memory/reading"})),
                ("base_record_create", book("next")),
                ("fs_delete_file", json!({"path": "memory/reading.base", "hard": true})),
                (
                    "fs_move_file",
                    json!({"source": "memory/reading.base", "destination": "memory/books.base"}),
                ),
            ] {
                let code = refused(&server, tool, arguments).await?;
                assert_eq!(code, "records/primary-changed", "{tool} with {replacement:?}");
            }
            assert!(!vault.path(SECOND).exists(), "nothing was written as a note");
        }

        // A sidecar that declares the store again is enough: its records are found by the base's path.
        let server = server(&vault)?;
        assert_eq!(
            refused(&server, "fs_read_text_file", json!({"path": FIRST})).await?,
            "records/primary-changed"
        );
        vault.put("memory/reading.md", &sidecar(0, SQLITE))?;
        ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
        let created = ok(&server, "base_record_create", book("next")).await?;
        assert_eq!(created["key"], json!("BOOK-002"));
    }
    Ok(())
}

#[tokio::test]
async fn a_base_whose_records_are_all_deleted_may_go_back_to_notes() -> Result<(), BoxError> {
    let (vault, server) = one_book().await?;
    ok(&server, "fs_delete_file", json!({"path": FIRST, "hard": true})).await?;
    vault.put("memory/reading.md", &sidecar(1, ""))?;

    let created = ok(&server, "base_record_create", book("next")).await?;

    assert_eq!(created["key"], json!("BOOK-002"));
    assert!(vault.path(SECOND).exists());
    Ok(())
}

/// Points the reading base's filters at `folder`, as anything outside the server would.
fn refolder(vault: &RecordVault, from: &str, to: &str) -> Result<(), BoxError> {
    let held = vault.file("memory/reading.base")?;
    let changed = held.replace(from, to);
    assert_ne!(held, changed, "{held}");
    vault.put("memory/reading.base", &changed)
}

#[tokio::test]
async fn filters_that_leave_records_outside_their_folder_refuse_the_base_until_they_hold_them_again()
-> Result<(), BoxError> {
    let shelved = "memory/reading/shelf/book-002.md";
    for (from, to) in [
        // Another folder, and the same one without the folders below it.
        ("file.inFolder(\"memory/reading\")", "file.inFolder(\"memory/library\")"),
        ("file.inFolder(\"memory/reading\")", "file.folder == \"memory/reading\""),
    ] {
        let (vault, running) = one_book().await?;
        ok(
            &running,
            "fs_write_file",
            json!({"path": shelved, "content": note("BOOK-002", "a")}),
        )
        .await?;
        refolder(&vault, from, to)?;

        for server in [&running, &server(&vault)?] {
            for (tool, arguments) in [
                ("fs_read_text_file", json!({"path": FIRST})),
                ("fs_read_text_file", json!({"path": shelved})),
                (
                    "fs_write_file",
                    json!({"path": shelved, "content": note("BOOK-002", "b")}),
                ),
                ("fs_list_directory", json!({"path": "memory/reading"})),
                ("base_query", json!({"path": "memory/reading.base"})),
                ("base_record_create", book("next")),
            ] {
                let code = refused(server, tool, arguments).await?;
                assert_eq!(code, "records/folder-changed", "{tool} with {to}");
            }
            let report = ok(server, "doctor", json!({})).await?;
            let found = report["checks"]
                .as_array()
                .is_some_and(|checks| checks.iter().any(|check| check["kind"] == "record_folder_changed"));
            assert!(found, "{report}");
        }
        assert!(!vault.path(shelved).exists(), "nothing was written as a note");

        refolder(&vault, to, from)?;
        ok(&running, "fs_read_text_file", json!({"path": shelved})).await?;
        let created = ok(&running, "base_record_create", book("next")).await?;
        assert_eq!(created["key"], json!("BOOK-003"));
    }
    Ok(())
}

#[tokio::test]
async fn filters_may_change_to_any_folder_that_holds_every_record() -> Result<(), BoxError> {
    let (vault, server) = one_book().await?;
    let (below, direct) = ("file.inFolder(\"memory/reading\")", "file.folder == \"memory/reading\"");
    refolder(&vault, below, direct)?;
    ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
    refolder(&vault, direct, below)?;
    ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
    ok(&server, "fs_delete_file", json!({"path": FIRST, "hard": true})).await?;

    refolder(&vault, below, "file.inFolder(\"library\")")?;
    let created = ok(&server, "base_record_create", book("next")).await?;

    assert_eq!(created["path"], json!("library/book-002.md"));
    Ok(())
}

/// Each base takes a path the register still records for the other, so neither row can simply follow its own.
#[tokio::test]
async fn two_bases_that_swapped_names_are_each_still_written() -> Result<(), BoxError> {
    let (vault, first) = one_book().await?;
    vault.put("memory/games.base", "filters: file.inFolder(\"memory/games\")\n")?;
    vault.put(
        "memory/games.md",
        &sidecar(0, SQLITE).replace("reading.base|reading", "games.base|games"),
    )?;
    ok(&first, "base_record_create", book_in("memory/games.base")).await?;
    for file in ["base", "md"] {
        vault.rename(&format!("memory/reading.{file}"), &format!("memory/held.{file}"))?;
        vault.rename(&format!("memory/games.{file}"), &format!("memory/reading.{file}"))?;
        vault.rename(&format!("memory/held.{file}"), &format!("memory/games.{file}"))?;
    }
    let server = server(&vault)?;

    for base in ["memory/games.base", "memory/reading.base"] {
        let created = ok(&server, "base_record_create", book_in(base)).await?;
        assert_eq!(created["key"], json!("BOOK-002"), "{base}");
    }

    let paths: Vec<String> = vault.register()?.into_iter().map(|row| row.path).collect();
    assert_eq!(paths, ["memory/games.base", "memory/reading.base"]);
    Ok(())
}

#[tokio::test]
async fn deleting_a_record_of_a_renamed_base_records_its_new_path() -> Result<(), BoxError> {
    let (vault, server) = one_book().await?;
    rename_both(&vault)?;

    ok(&server, "fs_delete_file", json!({"path": FIRST})).await?;

    let paths: Vec<String> = vault.register()?.into_iter().map(|row| row.path).collect();
    assert_eq!(paths, ["memory/books.base"]);
    Ok(())
}

/// A sidecar too broken to give up its id still says that a database held its records, so none is made in its place.
#[tokio::test]
async fn a_sidecar_that_cannot_be_read_still_tells_of_a_lost_database() -> Result<(), BoxError> {
    let (vault, _) = one_book().await?;
    std::fs::remove_file(vault.database())?;
    vault.put("memory/reading.md", "---\nprimary: sqlite\nbase_id: [\n---\n")?;
    vault.put("memory/games.base", "filters: file.inFolder(\"memory/games\")\n")?;
    vault.put(
        "memory/games.md",
        &sidecar(0, SQLITE).replace("reading.base|reading", "games.base|games"),
    )?;
    let server = server(&vault)?;

    let code = refused(&server, "base_record_create", book_in("memory/games.base")).await?;

    assert_eq!(code, "records/database-missing");
    assert!(!vault.database().exists());
    Ok(())
}

/// With the original's files gone, its copy is the renamed base, even to a question that concerns the copy alone.
#[tokio::test]
async fn a_copy_is_served_once_the_original_has_gone() -> Result<(), BoxError> {
    let (vault, server) = one_book().await?;
    copy_both(&vault, "memory/reading", "memory/books")?;
    assert_copied(&server, "memory/books.base").await?;

    std::fs::remove_file(vault.path("memory/reading.base"))?;
    std::fs::remove_file(vault.path("memory/reading.md"))?;

    let created = ok(&server, "base_record_create", book_in("memory/books.base")).await?;
    assert_eq!(created["key"], json!("BOOK-002"));
    Ok(())
}
