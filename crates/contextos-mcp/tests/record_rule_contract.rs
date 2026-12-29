//! Which bases a database's marker speaks for: a base that may be the one whose records a database holds is refused or
//! adopts it, and is never read as new, however its files have been moved, renamed, copied, or edited. Bases that
//! cannot be that one are served as usual.

mod support;

use contextos_mcp::ContextOsServer;
use contextos_records::{DatabaseId, Owner, mark_primary};
use serde_json::{Value, json};
use support::record_copy::{COPIED, holding, written};
use support::record_lost::{FIRST, books, finding, findings, record_state, text};
use support::record_marked::{Fault, SIDECAR, strip};
use support::record_notes::{NOTES, WITHOUT_NOTES, read, redeclare, server};
use support::record_vault::{BoxError, RecordVault, SQLITE, book, note, ok, refused, sidecar};

const BASE: &str = "memory/reading.base";
const MOVED: &str = "memory/books.base";
const MOVED_SIDECAR: &str = "memory/books.md";
const OTHER: &str = "0123456789abcdef0123456789abcdef";
const BOTH: [&str; 2] = [WITHOUT_NOTES, NOTES];
const FILMS: &str =
    "filters: file.inFolder(\"memory/films\")\nviews:\n  - type: table\n    name: All\n    order:\n      - file.name\n";

fn book_in(base: &str) -> Value {
    let mut request = book("next");
    request["path"] = json!(base);
    request
}

fn database_of(vault: &RecordVault, id: &str) -> std::path::PathBuf {
    vault.state.path().join("records").join(format!("{id}.sqlite"))
}

/// Refuses every call on `base` with `code`, on a server just started, creating and changing no database.
async fn assert_refused(vault: &RecordVault, base: &str, code: &str) -> Result<(), BoxError> {
    let before = record_state(vault)?;
    let server = server(vault)?;
    assert_eq!(refused(&server, "base_record_create", book_in(base)).await?, code);
    assert_eq!(
        refused(&server, "fs_read_text_file", json!({"path": FIRST})).await?,
        code
    );
    let write = json!({"path": "memory/reading/book-009.md", "content": note("BOOK-009", "a")});
    assert_eq!(refused(&server, "fs_write_file", write).await?, code);
    assert_eq!(record_state(vault)?, before, "a database or marker changed");
    Ok(())
}

/// The base is served from the database it had, and keys carry on from it.
async fn assert_adopted(vault: &RecordVault, base: &str, id: &str) -> Result<(), BoxError> {
    let server = server(vault)?;
    assert!(read(&server, FIRST).await?.contains("BOOK-001"));
    let created = ok(&server, "base_record_create", book_in(base)).await?;
    assert_eq!(created["key"], json!("BOOK-003"));
    assert_eq!(vault.databases()?, [database_of(vault, id)]);
    Ok(())
}

/// Takes the id out of the sidecar at `relative` with a tool.
async fn drop_by_tool(server: &ContextOsServer, vault: &RecordVault, relative: &str, tool: &'static str) -> Value {
    if tool == "frontmatter_update" {
        return json!({"path": relative, "patch": {"database_id": null}});
    }
    let held = ok(server, "fs_read_text_file", json!({"path": relative})).await;
    let content: String = vault
        .file(relative)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.starts_with("database_id"))
        .flat_map(|line| [line, "\n"])
        .collect();
    let hash = held.map(|held| held["content_hash"].clone()).unwrap_or_default();
    json!({"path": relative, "content": content, "expected_hash": hash})
}

async fn moved_by_tool(declaration: &str) -> Result<(RecordVault, String), BoxError> {
    let vault = books(declaration).await?;
    let id = vault.database_id(SIDECAR)?;
    ok(
        &server(&vault)?,
        "fs_move_file",
        json!({"source": BASE, "destination": MOVED}),
    )
    .await?;
    assert_eq!(vault.markers()?, [(id.clone(), MOVED.to_owned())]);
    Ok((vault, id))
}

#[tokio::test]
async fn a_base_moved_by_a_tool_keeps_its_database_when_the_id_is_then_dropped() -> Result<(), BoxError> {
    for declaration in BOTH {
        for by in ["fs_write_file", "frontmatter_update", "hand"] {
            let (vault, id) = moved_by_tool(declaration).await?;
            if by == "hand" {
                strip(&vault, MOVED_SIDECAR, "database_id")?;
            } else {
                let server = server(&vault)?;
                let arguments = drop_by_tool(&server, &vault, MOVED_SIDECAR, by).await;
                ok(&server, by, arguments).await?;
            }

            assert_adopted(&vault, MOVED, &id).await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_base_moved_by_a_tool_is_refused_once_its_database_is_lost_and_its_id_dropped() -> Result<(), BoxError> {
    for declaration in BOTH {
        let (vault, id) = moved_by_tool(declaration).await?;
        std::fs::remove_file(database_of(&vault, &id))?;
        strip(&vault, MOVED_SIDECAR, "database_id")?;

        assert_refused(&vault, MOVED, "records/database-missing").await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_folder_holding_a_base_moved_by_a_tool_takes_the_database_with_it() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    vault.put("bases/reading.base", &vault.file(BASE)?)?;
    vault.put("bases/reading.md", &vault.file(SIDECAR)?)?;
    std::fs::remove_file(vault.path(BASE))?;
    std::fs::remove_file(vault.path(SIDECAR))?;
    let first = server(&vault)?;
    let created = ok(&first, "base_record_create", book_in("bases/reading.base")).await?;
    assert_eq!(created["key"], json!("BOOK-001"));
    ok(&first, "fs_delete_file", json!({"path": FIRST, "hard": true})).await?;
    let id = vault.database_id("bases/reading.md")?;

    ok(
        &first,
        "fs_move_file",
        json!({"source": "bases", "destination": "config/bases"}),
    )
    .await?;

    assert_eq!(vault.markers()?, [(id.clone(), "config/bases/reading.base".to_owned())]);
    strip(&vault, "config/bases/reading.md", "database_id")?;
    let created = ok(
        &server(&vault)?,
        "base_record_create",
        book_in("config/bases/reading.base"),
    )
    .await?;
    assert_eq!(created["key"], json!("BOOK-002"));
    assert_eq!(vault.databases()?, [database_of(&vault, &id)]);
    Ok(())
}

#[tokio::test]
async fn a_base_whose_database_cannot_follow_it_is_not_moved() -> Result<(), BoxError> {
    for fault in [Fault::Damaged, Fault::Missing, Fault::Locked] {
        let vault = books(WITHOUT_NOTES).await?;
        let server = server(&vault)?;
        let id = vault.database_id(SIDECAR)?;
        let holder = fault.put(&database_of(&vault, &id))?;
        let held = (vault.file(BASE)?, vault.file(SIDECAR)?, vault.markers()?);

        let request = json!({"source": BASE, "destination": MOVED});
        assert_eq!(refused(&server, "fs_move_file", request).await?, fault.code());

        assert_eq!((vault.file(BASE)?, vault.file(SIDECAR)?, vault.markers()?), held);
        assert!(!vault.path(MOVED).exists() && !vault.path(MOVED_SIDECAR).exists());
        drop(holder);
    }
    Ok(())
}

fn rename_both(vault: &RecordVault) -> Result<(), BoxError> {
    vault.rename(BASE, MOVED)?;
    vault.rename(SIDECAR, MOVED_SIDECAR)
}

#[tokio::test]
async fn a_tool_cannot_drop_the_id_of_a_base_renamed_outside_the_server() -> Result<(), BoxError> {
    for declaration in BOTH {
        let vault = books(declaration).await?;
        rename_both(&vault)?;
        let server = server(&vault)?;
        let held = vault.file(MOVED_SIDECAR)?;

        for tool in ["fs_write_file", "frontmatter_update"] {
            let arguments = drop_by_tool(&server, &vault, MOVED_SIDECAR, tool).await;
            assert_eq!(refused(&server, tool, arguments).await?, "records/database-unnamed");
            assert_eq!(vault.file(MOVED_SIDECAR)?, held);
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_base_renamed_outside_the_server_that_loses_its_id_is_refused_for_its_folder() -> Result<(), BoxError> {
    for declaration in BOTH {
        for lost in [false, true] {
            let vault = books(declaration).await?;
            let id = vault.database_id(SIDECAR)?;
            rename_both(&vault)?;
            strip(&vault, MOVED_SIDECAR, "database_id")?;
            let code = if lost {
                std::fs::remove_file(database_of(&vault, &id))?;
                "records/database-missing"
            } else {
                "records/database-unnamed"
            };

            assert_refused(&vault, MOVED, code).await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_healthy_primary_is_not_passed_over_for_another_id_called_a_copy() -> Result<(), BoxError> {
    for notes_primary in [false, true] {
        for declaration in BOTH {
            let vault = books(declaration).await?;
            let id = vault.database_id(SIDECAR)?;
            redeclare(&vault, &id, OTHER)?;
            redeclare(&vault, "database_id:", "database_role: secondary\ndatabase_id:")?;
            if notes_primary {
                let held = if declaration == NOTES { "notes" } else { "none" };
                redeclare(
                    &vault,
                    &format!("primary: sqlite\nsecondary: {held}"),
                    "primary: notes\nsecondary: sqlite",
                )?;
            }

            assert_refused(&vault, BASE, "records/database-unnamed").await?;

            let server = server(&vault)?;
            let found = finding(&server, "record_database_unnamed").await?;
            assert_eq!(text(&found, "status"), "fail", "{found}");
            assert!(text(&found, "message").contains("records/database-unnamed"), "{found}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_tool_cannot_replace_the_id_of_a_primary_or_call_it_a_copy() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let id = vault.database_id(SIDECAR)?;
    let server = server(&vault)?;
    let held = vault.file(SIDECAR)?;

    for patch in [json!({"database_id": OTHER}), json!({"database_role": "secondary"})] {
        let request = json!({"path": SIDECAR, "patch": patch});
        assert_eq!(
            refused(&server, "frontmatter_update", request).await?,
            "records/database-primary"
        );
        assert_eq!(vault.file(SIDECAR)?, held);
    }
    assert_eq!(vault.database_id(SIDECAR)?, id);
    Ok(())
}

#[tokio::test]
async fn an_original_that_loses_its_id_beside_a_copy_keeping_it_is_refused() -> Result<(), BoxError> {
    for declaration in BOTH {
        for lost in [false, true] {
            let vault = books(declaration).await?;
            let id = vault.database_id(SIDECAR)?;
            // Its own folder, or the two would be refused for sharing one.
            let copy = vault.file(BASE)?.replace("memory/reading", "memory/copies");
            vault.put("memory/copy.base", &copy)?;
            vault.put("memory/copy.md", &vault.file(SIDECAR)?)?;
            strip(&vault, SIDECAR, "database_id")?;
            let code = if lost {
                std::fs::remove_file(database_of(&vault, &id))?;
                "records/database-missing"
            } else {
                "records/database-unnamed"
            };
            let before = record_state(&vault)?;

            let server = server(&vault)?;
            assert_eq!(refused(&server, "base_record_create", book("next")).await?, code);

            assert_eq!(record_state(&vault)?, before, "{declaration} {lost}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_plain_base_beside_a_removed_base_of_records_is_served() -> Result<(), BoxError> {
    for fault in [Fault::Locked, Fault::Missing] {
        let vault = books(WITHOUT_NOTES).await?;
        let id = vault.database_id(SIDECAR)?;
        std::fs::remove_file(vault.path(BASE))?;
        vault.put("memory/films.base", FILMS)?;
        vault.put("memory/films/a.md", "A film.\n")?;
        let holder = fault.put(&database_of(&vault, &id))?;
        let server = server(&vault)?;

        ok(&server, "fs_read_text_file", json!({"path": "memory/films/a.md"})).await?;
        ok(&server, "base_query", json!({"path": "memory/films.base"})).await?;
        let write = json!({"path": "memory/films/b.md", "content": "B.\n"});
        ok(&server, "fs_write_file", write).await?;
        drop(holder);
    }
    Ok(())
}

#[tokio::test]
async fn a_promotion_stopped_after_its_marker_and_given_up_does_not_refuse_the_base() -> Result<(), BoxError> {
    for (role_removed, secondary) in [(false, "sqlite"), (true, "sqlite"), (false, "none")] {
        let first = written("BOOK-001", "next");
        let vault = holding(COPIED, 1, &[(FIRST, &first)])?;
        drop(server(&vault)?);
        let id = vault.database_id(SIDECAR)?;
        mark_primary(
            vault.state.path(),
            &DatabaseId::try_from(id.as_str())?,
            &Owner {
                base: BASE.to_owned(),
                folder: "memory/reading".to_owned(),
                includes_subfolders: true,
            },
        )?;
        if role_removed {
            redeclare(&vault, "database_role: secondary\n", "")?;
        }
        if secondary == "none" {
            redeclare(&vault, "secondary: sqlite", "secondary: none")?;
        }
        drop(server(&vault)?);
        assert_eq!(
            vault.markers()?,
            [] as [(String, String); 0],
            "{role_removed} {secondary}"
        );

        std::fs::remove_file(database_of(&vault, &id))?;
        let server = server(&vault)?;

        assert!(read(&server, FIRST).await?.contains("BOOK-001"));
        let write = json!({"path": "memory/reading/new.md", "content": note("new", "a")});
        ok(&server, "fs_write_file", write).await?;
    }
    Ok(())
}

#[tokio::test]
async fn new_and_plain_bases_are_served_while_another_bases_database_is_lost() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    std::fs::remove_file(database_of(&vault, &vault.database_id(SIDECAR)?))?;
    vault.put("memory/films.base", FILMS)?;
    vault.put("memory/films/a.md", "A film.\n")?;
    vault.put("memory/games.base", "filters: file.inFolder(\"memory/games\")\n")?;
    let games = sidecar(0, SQLITE).replace("reading.base|reading", "games.base|games");
    vault.put("memory/games.md", &games)?;
    let server = server(&vault)?;

    ok(&server, "fs_read_text_file", json!({"path": "memory/films/a.md"})).await?;
    let created = ok(&server, "base_record_create", book_in("memory/games.base")).await?;

    assert_eq!(created["key"], json!("BOOK-001"));
    assert_eq!(findings(&server).await?.len(), 1, "only the lost database");
    Ok(())
}

#[tokio::test]
async fn a_move_the_marker_cannot_follow_is_put_back() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    let server = server(&vault)?;
    let id = vault.database_id(SIDECAR)?;
    let held = (vault.file(BASE)?, vault.file(SIDECAR)?, vault.markers()?);
    // Where the new marker is written before it takes the old one's place.
    std::fs::create_dir(vault.state.path().join(format!("records/{id}.primary.new")))?;

    let request = json!({"source": BASE, "destination": MOVED});
    assert_eq!(refused(&server, "fs_move_file", request).await?, "records/storage");

    assert_eq!((vault.file(BASE)?, vault.file(SIDECAR)?, vault.markers()?), held);
    assert!(!vault.path(MOVED).exists() && !vault.path(MOVED_SIDECAR).exists());
    std::fs::remove_dir(vault.state.path().join(format!("records/{id}.primary.new")))?;
    assert_adopted(&vault, BASE, &id).await
}

#[tokio::test]
async fn another_bases_abandoned_database_named_in_place_of_a_primary_is_not_served() -> Result<(), BoxError> {
    for declaration in BOTH {
        let vault = books(declaration).await?;
        let id = vault.database_id(SIDECAR)?;
        vault.put("memory/games.base", "filters: file.inFolder(\"memory/games\")\n")?;
        let games = sidecar(0, SQLITE).replace("reading.base|reading", "games.base|games");
        vault.put("memory/games.md", &games)?;
        let first = server(&vault)?;
        ok(&first, "base_record_create", book_in("memory/games.base")).await?;
        let abandoned = vault.database_id("memory/games.md")?;
        // Emptied, so that nothing in it lies outside the folder of the base that is made to name it.
        let record = json!({"path": "memory/games/book-001.md", "hard": true});
        ok(&first, "fs_delete_file", record).await?;
        std::fs::remove_file(vault.path("memory/games.base"))?;
        std::fs::remove_file(vault.path("memory/games.md"))?;
        std::fs::remove_dir_all(vault.path("memory/games")).ok();
        redeclare(&vault, &id, &abandoned)?;

        assert_refused(&vault, BASE, "records/database-unnamed").await?;
    }
    Ok(())
}

/// Copies the reading base to one of its own folder that keeps its id, then renames the original by hand.
fn copied_then_renamed(vault: &RecordVault) -> Result<(), BoxError> {
    let copy = vault.file(BASE)?.replace("memory/reading", "memory/copies");
    vault.put("memory/copy.base", &copy)?;
    vault.put("memory/copy.md", &vault.file(SIDECAR)?)?;
    rename_both(vault)
}

#[tokio::test]
async fn a_base_renamed_by_hand_that_loses_its_id_is_refused_though_a_copy_keeps_it() -> Result<(), BoxError> {
    for declaration in BOTH {
        for lost in [false, true] {
            let vault = books(declaration).await?;
            let id = vault.database_id(SIDECAR)?;
            // Emptied, or the copy would be refused for its folder and claim the one the records are in.
            let server = server(&vault)?;
            for record in [FIRST, "memory/reading/book-002.md"] {
                ok(&server, "fs_delete_file", json!({"path": record, "hard": true})).await?;
            }
            drop(server);
            copied_then_renamed(&vault)?;
            strip(&vault, MOVED_SIDECAR, "database_id")?;
            let code = if lost {
                std::fs::remove_file(database_of(&vault, &id))?;
                "records/database-missing"
            } else {
                "records/database-unnamed"
            };

            assert_refused(&vault, MOVED, code).await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_base_renamed_by_hand_with_its_id_is_served_beside_a_base_of_notes_over_its_folder() -> Result<(), BoxError> {
    let vault = books(WITHOUT_NOTES).await?;
    rename_both(&vault)?;
    let shelf = FILMS.replace("memory/films", "memory/reading");
    vault.put("memory/shelf.base", &shelf)?;
    let server = server(&vault)?;

    ok(&server, "base_query", json!({"path": "memory/shelf.base"})).await?;
    let created = ok(&server, "base_record_create", book_in(MOVED)).await?;

    assert_eq!(created["key"], json!("BOOK-003"));
    assert!(findings(&server).await?.iter().all(|found| found["status"] == "pass"));
    Ok(())
}
