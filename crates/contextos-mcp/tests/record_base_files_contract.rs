//! What the file tools do to a SQLite base's own two files: they are moved as one, neither the sidecar nor a base
//! whose database holds records can be taken away, and bases of notes are left as they always were.

mod support;

use contextos_mcp::ContextOsServer;
use serde_json::{Value, json};
use support::record_marked::Fault;
use support::record_notes::server;
use support::record_vault::{BoxError, READING_BASE, RecordVault, book, call, ok, refused, sidecar};

const FIRST: &str = "memory/reading/book-001.md";

async fn one_book() -> Result<(RecordVault, ContextOsServer), BoxError> {
    let vault = RecordVault::sqlite()?;
    let server = server(&vault)?;
    ok(&server, "base_record_create", book("next")).await?;
    Ok((vault, server))
}

/// As [`one_book`], with the base, its sidecar, and its records folder together under `library`.
async fn one_shelved_book() -> Result<(RecordVault, ContextOsServer), BoxError> {
    let vault = RecordVault::sqlite()?;
    vault.put(
        "library/reading.base",
        &READING_BASE.replace("memory/reading", "library/reading"),
    )?;
    vault.put("library/reading.md", &vault.file("memory/reading.md")?)?;
    std::fs::remove_file(vault.path("memory/reading.base"))?;
    std::fs::remove_file(vault.path("memory/reading.md"))?;
    let server = server(&vault)?;
    let mut first = book("next");
    first["path"] = json!("library/reading.base");
    ok(&server, "base_record_create", first).await?;
    Ok((vault, server))
}

fn moving(source: &str, destination: &str) -> Value {
    json!({"source": source, "destination": destination})
}

fn deleting(path: &str) -> Value {
    json!({"path": path, "hard": true})
}

/// The text of every operation log note.
fn log(vault: &RecordVault) -> Result<String, BoxError> {
    let mut text = String::new();
    let mut folders = vec![vault.path("memory/log")];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder)? {
            let path = entry?.path();
            if path.is_dir() {
                folders.push(path);
            } else {
                text.push_str(&std::fs::read_to_string(path)?);
            }
        }
    }
    Ok(text)
}

/// Both files are where they were, and the records are still served.
async fn assert_unmoved(vault: &RecordVault, server: &ContextOsServer) -> Result<(), BoxError> {
    assert!(vault.path("memory/reading.base").is_file());
    assert!(vault.path("memory/reading.md").is_file());
    ok(server, "fs_read_text_file", json!({"path": FIRST})).await?;
    Ok(())
}

#[tokio::test]
async fn moving_a_base_takes_its_sidecar_along_as_one_operation() -> Result<(), BoxError> {
    let (vault, server) = one_book().await?;
    let id = vault.base_id("memory/reading.md")?;

    ok(
        &server,
        "fs_move_file",
        moving("memory/reading.base", "bases/books.base"),
    )
    .await?;

    assert!(vault.path("bases/books.base").is_file());
    assert!(!vault.path("memory/reading.base").exists());
    assert!(!vault.path("memory/reading.md").exists());
    assert_eq!(vault.base_id("bases/books.md")?, id);
    server.flush_substrates()?;
    let logged = log(&vault)?;
    let moves: Vec<&str> = logged.lines().filter(|line| line.contains("bases/books")).collect();
    let named = [
        "memory/reading.base",
        "bases/books.base",
        "memory/reading.md",
        "bases/books.md",
    ];
    assert!(
        moves.iter().any(|line| named.iter().all(|path| line.contains(path))),
        "{logged}"
    );
    ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
    let mut again = book("next");
    again["path"] = json!("bases/books.base");
    assert_eq!(
        ok(&server, "base_record_create", again).await?["key"],
        json!("BOOK-002")
    );
    Ok(())
}

#[tokio::test]
async fn a_base_is_not_moved_when_either_destination_is_taken() -> Result<(), BoxError> {
    for taken in ["memory/books.base", "memory/books.md"] {
        let (vault, server) = one_book().await?;
        vault.put(taken, "Taken.\n")?;

        let code = refused(
            &server,
            "fs_move_file",
            moving("memory/reading.base", "memory/books.base"),
        )
        .await?;

        assert_eq!(code, "io/destination-exists", "{taken}");
        assert_eq!(vault.file(taken)?, "Taken.\n");
        assert_unmoved(&vault, &server).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_base_is_not_moved_where_it_would_stop_being_one() -> Result<(), BoxError> {
    let (vault, server) = one_book().await?;

    for destination in ["memory/reading.txt", ".trash/reading.base"] {
        let code = refused(&server, "fs_move_file", moving("memory/reading.base", destination)).await?;

        assert_eq!(code, "records/base-move-unsupported", "{destination}");
        assert_unmoved(&vault, &server).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_folder_holding_a_base_and_its_sidecar_moves_with_both() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    vault.put("bases/reading.base", READING_BASE)?;
    vault.put("bases/reading.md", &vault.file("memory/reading.md")?)?;
    std::fs::remove_file(vault.path("memory/reading.base"))?;
    std::fs::remove_file(vault.path("memory/reading.md"))?;
    let server = server(&vault)?;
    let mut first = book("next");
    first["path"] = json!("bases/reading.base");
    ok(&server, "base_record_create", first).await?;

    ok(&server, "fs_move_file", moving("bases", "config")).await?;

    ok(&server, "fs_read_text_file", json!({"path": FIRST})).await?;
    let mut second = book("next");
    second["path"] = json!("config/reading.base");
    assert_eq!(
        ok(&server, "base_record_create", second).await?["key"],
        json!("BOOK-002")
    );
    Ok(())
}

#[tokio::test]
async fn a_folder_holding_a_base_and_its_records_is_neither_moved_nor_deleted() -> Result<(), BoxError> {
    let (vault, server) = one_shelved_book().await?;

    assert_eq!(
        refused(&server, "fs_move_file", moving("library", "archive")).await?,
        "records/base-move-unsupported"
    );
    // The tools never delete a folder with anything in it.
    assert_eq!(
        refused(&server, "fs_delete_file", deleting("library")).await?,
        "io/directory-not-empty"
    );

    assert!(vault.path("library/reading.base").is_file());
    ok(
        &server,
        "fs_read_text_file",
        json!({"path": "library/reading/book-001.md"}),
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_sidecar_is_neither_moved_nor_deleted_on_its_own() -> Result<(), BoxError> {
    let (vault, server) = one_book().await?;

    assert_eq!(
        refused(&server, "fs_move_file", moving("memory/reading.md", "memory/books.md")).await?,
        "records/sidecar-move-unsupported"
    );
    assert_eq!(
        refused(&server, "fs_delete_file", deleting("memory/reading.md")).await?,
        "records/sidecar-delete-unsupported"
    );
    assert_unmoved(&vault, &server).await
}

#[tokio::test]
async fn a_base_is_deleted_only_once_its_database_holds_no_record() -> Result<(), BoxError> {
    let (vault, server) = one_book().await?;

    assert_eq!(
        refused(&server, "fs_delete_file", deleting("memory/reading.base")).await?,
        "records/base-holds-records"
    );
    assert_unmoved(&vault, &server).await?;

    ok(&server, "fs_delete_file", deleting(FIRST)).await?;
    ok(&server, "fs_delete_file", deleting("memory/reading.base")).await?;
    assert!(vault.path("memory/reading.md").is_file(), "the sidecar is left");
    ok(&server, "fs_delete_file", deleting("memory/reading.md")).await?;
    assert_eq!(vault.register()?.len(), 1, "no path deletes a database");
    Ok(())
}

#[tokio::test]
async fn a_base_whose_database_is_missing_is_not_deleted() -> Result<(), BoxError> {
    let (vault, server) = one_book().await?;
    let server = vault.lose_under(server, support::record_notes::server)?;

    assert_eq!(
        refused(&server, "fs_delete_file", deleting("memory/reading.base")).await?,
        "records/database-missing"
    );
    assert!(vault.path("memory/reading.base").is_file());
    Ok(())
}

#[tokio::test]
async fn the_files_of_a_base_of_notes_are_moved_and_deleted_as_any_files() -> Result<(), BoxError> {
    let vault = RecordVault::declared("")?;
    vault.put("memory/reading.md", &sidecar(1, ""))?;
    vault.put(FIRST, "---\nid: BOOK-001\n---\n")?;
    let server = server(&vault)?;

    ok(
        &server,
        "fs_move_file",
        moving("memory/reading.base", "memory/books.base"),
    )
    .await?;
    assert!(vault.path("memory/reading.md").is_file(), "the sidecar stays");
    ok(&server, "fs_move_file", moving("memory/reading.md", "memory/books.md")).await?;
    ok(&server, "fs_delete_file", deleting("memory/books.md")).await?;
    let result = call(&server, "fs_delete_file", deleting("memory/books.base")).await?;
    assert_eq!(result.is_error, Some(false), "{result:?}");
    assert!(vault.path(FIRST).is_file());
    Ok(())
}

/// Both ways of carrying a base across vaults: its own file, and a folder holding it with its records.
#[tokio::test]
async fn a_base_of_records_is_not_moved_to_another_vault() -> Result<(), BoxError> {
    let (vault, _) = one_shelved_book().await?;
    let other = RecordVault::empty()?;
    let mut config = vault.configured()?;
    let mut second = RecordVault::config(other.vault.path(), other.state.path(), other.sqlite.path())?;
    config.vaults.append(&mut second.vaults);
    let server = ContextOsServer::try_from(config)?;
    let elsewhere = other.path("library");

    let between = |source: &str, destination: std::path::PathBuf| {
        moving(&vault.path(source).to_string_lossy(), &destination.to_string_lossy())
    };
    let file = between("library/reading.base", other.path("reading.base"));
    let base = refused(&server, "fs_move_file", file).await?;
    let folder = refused(&server, "fs_move_file", between("library", elsewhere.clone())).await?;

    assert_eq!(base, "records/base-move-unsupported");
    assert_eq!(folder, "records/base-move-unsupported");
    assert!(vault.path("library/reading.base").is_file());
    assert!(vault.path("library/reading.md").is_file());
    assert!(!elsewhere.exists());
    Ok(())
}

/// Where the records of a base that cannot be served are is not told, so its own folder stays with them wherever they
/// lie.
#[tokio::test]
async fn a_folder_holding_an_unusable_base_that_has_records_is_not_moved() -> Result<(), BoxError> {
    let (vault, server) = one_book().await?;
    for extension in ["base", "md"] {
        vault.rename(
            &format!("memory/reading.{extension}"),
            &format!("bases/reading.{extension}"),
        )?;
    }
    std::fs::remove_file(vault.path("templates/reading.md"))?;

    let code = refused(&server, "fs_move_file", moving("bases", "archive")).await?;

    assert_eq!(code, "records/base-move-unsupported");
    assert!(vault.path("bases/reading.base").is_file());
    assert!(!vault.path("archive").exists());
    Ok(())
}

#[tokio::test]
async fn a_base_whose_database_cannot_be_used_is_not_deleted() -> Result<(), BoxError> {
    for fault in [Fault::Damaged, Fault::Locked] {
        let (vault, server) = one_book().await?;
        let holder = fault.put(&vault.database())?;

        let code = refused(&server, "fs_delete_file", deleting("memory/reading.base")).await?;

        assert_eq!(code, fault.code(), "{fault:?}");
        assert!(vault.path("memory/reading.base").is_file(), "{fault:?}");
        drop(holder);
    }
    Ok(())
}

/// An id the database has no row for may be that of records in an older or newer copy of it.
#[tokio::test]
async fn a_base_the_database_does_not_have_is_not_deleted() -> Result<(), BoxError> {
    let (vault, server) = one_book().await?;
    let id = vault.base_id("memory/reading.md")?;
    let held = vault.file("memory/reading.md")?;
    vault.put(
        "memory/reading.md",
        &held.replace(&id, "0123456789abcdef0123456789abcdef"),
    )?;

    let code = refused(&server, "fs_delete_file", deleting("memory/reading.base")).await?;

    assert_eq!(code, "records/base-missing");
    assert!(vault.path("memory/reading.base").is_file());
    Ok(())
}

/// Copies the reading base and its sidecar, which leaves both naming the original's records folder and id.
fn copy_the_base(vault: &RecordVault) -> Result<(), BoxError> {
    vault.put("memory/copy.base", &vault.file("memory/reading.base")?)?;
    vault.put("memory/copy.md", &vault.file("memory/reading.md")?)
}

/// The path the one row of the register records.
fn registered_at(vault: &RecordVault) -> Result<Vec<String>, BoxError> {
    Ok(vault.register()?.into_iter().map(|row| row.path).collect())
}

#[tokio::test]
async fn moving_a_copy_of_a_base_leaves_the_originals_row_where_it_is() -> Result<(), BoxError> {
    let (vault, server) = one_book().await?;
    copy_the_base(&vault)?;

    ok(&server, "fs_move_file", moving("memory/copy.base", "memory/moved.base")).await?;

    assert_eq!(registered_at(&vault)?, ["memory/reading.base"]);
    ok(&server, "base_record_create", book("next")).await?;
    Ok(())
}

/// A sidecar that cannot be read may hold the id still, so its base is not taken to have given the row up.
#[tokio::test]
async fn an_original_whose_sidecar_cannot_be_read_keeps_its_row_when_a_copy_is_moved() -> Result<(), BoxError> {
    let (vault, server) = one_book().await?;
    copy_the_base(&vault)?;
    vault.put("memory/reading.md", "---\nprimary: sqlite\nbase_id: [\n---\n")?;

    // The move is made, warning that the unreadable sidecar could not be read.
    let request = moving("memory/copy.base", "memory/moved.base");
    let moved = call(&server, "fs_move_file", request).await?;

    assert_eq!(moved.is_error, Some(false), "{moved:?}");
    assert_eq!(registered_at(&vault)?, ["memory/reading.base"]);
    Ok(())
}

/// A file renamed to be a base beside a sidecar that is waiting for one is followed in the register like any base. No
/// database could be asked before the move, so it is put back afterwards.
#[tokio::test]
async fn a_file_made_a_base_by_a_move_is_put_back_when_the_register_cannot_follow() -> Result<(), BoxError> {
    let (vault, server) = one_book().await?;
    vault.rename("memory/reading.base", "memory/books.txt")?;
    vault.rename("memory/reading.md", "memory/books.md")?;
    Fault::Damaged.put(&vault.database())?;

    let code = refused(&server, "fs_move_file", moving("memory/books.txt", "memory/books.base")).await?;

    assert_eq!(code, "records/database-damaged");
    assert!(vault.path("memory/books.txt").is_file());
    assert!(!vault.path("memory/books.base").exists());
    Ok(())
}
