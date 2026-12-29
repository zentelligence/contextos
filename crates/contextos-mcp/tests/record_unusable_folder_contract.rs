//! A base that cannot be served keeps its records where they are: moving the folder they belong to would take the
//! notes and leave the records behind.

mod support;

use serde_json::{Value, json};
use support::record_marked::{Fault, state};
use support::record_notes::{NOTES, server};
use support::record_vault::{BoxError, RecordVault, TEMPLATE, book, ok, refused, sidecar};

const BASE: &str = "bases/reading.base";
const FILTERS: &str = "filters: file.inFolder(\"data/reading\")\n";

/// The reading base defined outside its records folder, holding one book.
async fn apart() -> Result<RecordVault, BoxError> {
    let vault = RecordVault::empty()?;
    vault.put("templates/reading.md", TEMPLATE)?;
    vault.put(BASE, FILTERS)?;
    vault.put("bases/reading.md", &sidecar(0, NOTES))?;
    std::fs::create_dir_all(vault.path("data/reading"))?;
    let mut request = book("next");
    request["path"] = json!(BASE);
    ok(&server(&vault)?, "base_record_create", request).await?;
    Ok(vault)
}

/// The moves that take the records folder's files elsewhere. No tool deletes a folder that still holds files.
fn takings() -> Vec<(&'static str, Value)> {
    vec![
        (
            "fs_move_file",
            json!({"source": "data/reading", "destination": "data/old"}),
        ),
        ("fs_move_file", json!({"source": "data", "destination": "archive"})),
    ]
}

#[tokio::test]
async fn a_folder_of_a_base_whose_template_is_broken_is_not_moved() -> Result<(), BoxError> {
    let vault = apart().await?;
    vault.put("templates/reading.md", "---\ncolumns: nonsense\n---\n")?;
    std::fs::create_dir_all(vault.path("data/reading/inner"))?;
    let server = server(&vault)?;
    let before = state(&vault)?;

    let mut inside = takings();
    inside.push((
        "fs_move_file",
        json!({"source": "data/reading/inner", "destination": "elsewhere"}),
    ));
    for (tool, arguments) in inside {
        let code = refused(&server, tool, arguments.clone()).await?;
        assert_eq!(code, "format/record-columns", "{tool} {arguments}");
    }

    assert_eq!(state(&vault)?, before);
    assert!(vault.path("data/reading").is_dir());
    Ok(())
}

/// Nothing says which folder the base holds but the database, which records it.
#[tokio::test]
async fn a_base_whose_definition_does_not_read_still_holds_the_folder_its_database_names() -> Result<(), BoxError> {
    let vault = apart().await?;
    vault.put(BASE, "filters: [\n")?;
    vault.put("other/a.md", "Elsewhere.\n")?;
    let server = server(&vault)?;

    for (tool, arguments) in takings() {
        let code = refused(&server, tool, arguments.clone()).await?;
        assert!(
            code.starts_with("records/") || code.starts_with("format/"),
            "{tool}: {code}"
        );
    }
    assert!(vault.path("data/reading").is_dir());
    ok(
        &server,
        "fs_move_file",
        json!({"source": "other", "destination": "moved"}),
    )
    .await?;
    Ok(())
}

/// With neither a readable definition nor a readable database, nothing says which folder is held, so only a folder
/// with notes in it, which may be the records', is kept where it is.
#[tokio::test]
async fn where_nothing_says_which_folder_is_held_folders_of_notes_stay() -> Result<(), BoxError> {
    let vault = apart().await?;
    vault.put(BASE, "filters: [\n")?;
    vault.put("attachments/a.txt", "x")?;
    vault.put("indexed/index.md", "x\n")?;
    let database = vault.databases()?.pop().ok_or("no database")?;
    Fault::Damaged.put(&database)?;
    let server = server(&vault)?;

    for (tool, arguments) in takings() {
        refused(&server, tool, arguments).await?;
    }
    for source in ["attachments", "indexed"] {
        let destination = format!("moved-{source}");
        ok(
            &server,
            "fs_move_file",
            json!({"source": source, "destination": destination}),
        )
        .await?;
    }
    Ok(())
}
