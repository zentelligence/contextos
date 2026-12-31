//! A base of records that cannot be read is said to be so by every reader, and none goes on as though its records
//! were not there.

mod support;

use contextos_mcp::ContextOsServer;
use serde_json::{Value, json};
use support::record_lost::{books, structured};
use support::record_marked::{Fault, strip};
use support::record_notes::{NOTES, WITHOUT_NOTES, server};
use support::record_vault::{BoxError, RecordVault, TEMPLATE, book, call, ok, refused, sidecar};

const INDEX: &str = "memory/reading/index.md";
const JOURNAL: &str = "memory/journal/day.md";

/// What can leave the one base of a vault unreadable, with the code each reader is to give.
#[derive(Clone, Copy, Debug)]
enum Trouble {
    Database(Fault),
    ColumnChanged,
}

const TROUBLES: [Trouble; 4] = [
    Trouble::Database(Fault::Missing),
    Trouble::Database(Fault::Damaged),
    Trouble::Database(Fault::Locked),
    Trouble::ColumnChanged,
];

impl Trouble {
    const fn code(self) -> &'static str {
        match self {
            Self::Database(fault) => fault.code(),
            Self::ColumnChanged => "records/column-changed",
        }
    }

    fn put(self, vault: &RecordVault) -> Result<Option<rusqlite::Connection>, BoxError> {
        match self {
            Self::Database(fault) => fault.put(&vault.database()),
            Self::ColumnChanged => {
                vault.put(
                    "templates/reading.md",
                    &TEMPLATE.replace("state: {type: text, required: true}", "state: {type: integer}"),
                )?;
                Ok(None)
            }
        }
    }
}

/// Two books in the base, and a journal note that is no record of it.
async fn library(declaration: &str) -> Result<RecordVault, BoxError> {
    let vault = books(declaration).await?;
    vault.put(JOURNAL, "---\nid: DAY-001\n---\nA day.\n")?;
    Ok(vault)
}

/// The vault indexed, with the summary of the first book written by hand.
async fn indexed(declaration: &str) -> Result<(RecordVault, String), BoxError> {
    let vault = library(declaration).await?;
    ok(&server(&vault)?, "vault_index_rebuild", json!({"path": "."})).await?;
    let index = vault.file(INDEX)?;
    let row = index
        .lines()
        .find(|line| line.contains("book-001"))
        .ok_or("no row for the first book")?;
    let mut cells: Vec<&str> = row.split('|').collect();
    let summary = cells.len().checked_sub(2).ok_or("no summary cell")?;
    cells[summary] = " Kept by hand ";
    let edited = index.replace(row, &cells.join("|"));
    vault.put(INDEX, &edited)?;
    std::fs::remove_file(vault.path("memory/journal/index.md"))?;
    Ok((vault, edited))
}

fn assert_left(vault: &RecordVault, edited: &str, context: &str) -> Result<(), BoxError> {
    assert_eq!(vault.file(INDEX)?, edited, "{context}");
    assert!(
        vault.file("memory/journal/index.md")?.contains("day.md"),
        "{context}: the rest of the subtree was not indexed"
    );
    Ok(())
}

#[tokio::test]
async fn a_rebuild_leaves_the_index_of_an_unreadable_base_as_it_is_and_says_so() -> Result<(), BoxError> {
    for declaration in [WITHOUT_NOTES, NOTES] {
        for trouble in [Trouble::Database(Fault::Damaged), Trouble::Database(Fault::Locked)] {
            let context = format!("{trouble:?} {declaration}");
            let (vault, edited) = indexed(declaration).await?;
            let _held = trouble.put(&vault)?;

            let result = call(&server(&vault)?, "vault_index_rebuild", json!({"path": "."})).await?;

            let body = result.structured_content.unwrap_or(Value::Null);
            assert_eq!(result.is_error, Some(false), "{context}: {body}");
            let warned = body["warnings"].as_array().cloned().unwrap_or_default();
            assert!(
                warned.iter().any(|warning| warning["path"] == INDEX
                    && warning["message"]
                        .as_str()
                        .is_some_and(|message| message.contains(trouble.code()))),
                "{context}: {body}"
            );
            assert_left(&vault, &edited, &context)?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn resolving_every_finding_leaves_the_index_of_an_unreadable_base_as_it_is() -> Result<(), BoxError> {
    for declaration in [WITHOUT_NOTES, NOTES] {
        for trouble in [Trouble::Database(Fault::Damaged), Trouble::Database(Fault::Locked)] {
            let context = format!("{trouble:?} {declaration}");
            let (vault, edited) = indexed(declaration).await?;
            let _held = trouble.put(&vault)?;

            let body = structured(&server(&vault)?, "doctor_resolve", json!({})).await?;

            let outcome = body["outcomes"]
                .as_array()
                .and_then(|outcomes| outcomes.iter().find(|outcome| outcome["kind"] == "managed_indexes"))
                .cloned()
                .ok_or_else(|| format!("{context}: no index outcome in {body}"))?;
            assert_eq!(outcome["resolved"], true, "{context}: {outcome}");
            assert!(
                outcome["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("left as")),
                "{context}: {outcome}"
            );
            assert_left(&vault, &edited, &context)?;
        }
    }
    Ok(())
}

async fn queried(server: &ContextOsServer, filters: &str) -> Result<Value, BoxError> {
    let definition = json!({"filters": filters, "order": ["file.path"]});
    let result = call(
        server,
        "base_query",
        json!({"definition": definition, "format": "json"}),
    )
    .await?;
    let body = result.structured_content.unwrap_or(Value::Null);
    assert_eq!(result.is_error, Some(false), "{body}");
    Ok(body)
}

fn left_out(body: &Value) -> Vec<(String, String)> {
    body["diagnostics"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|diagnostic| {
            let text = |field: &str| diagnostic[field].as_str().unwrap_or_default().to_owned();
            (text("code"), text("path"))
        })
        .collect()
}

fn named(code: &str) -> Vec<(String, String)> {
    vec![(code.to_owned(), "memory/reading.base".to_owned())]
}

#[tokio::test]
async fn a_query_over_more_than_one_base_names_each_base_it_left_out() -> Result<(), BoxError> {
    for declaration in [WITHOUT_NOTES, NOTES] {
        for trouble in TROUBLES {
            let context = format!("{trouble:?} {declaration}");
            let vault = library(declaration).await?;
            let _held = trouble.put(&vault)?;
            let server = server(&vault)?;

            let body = queried(&server, "file.inFolder(\"memory\")").await?;

            assert_eq!(left_out(&body), named(trouble.code()), "{context}: {body}");
            let table = body["content"].as_str().unwrap_or_default();
            assert!(table.contains(JOURNAL), "{context}: {body}");
            assert!(!table.contains("book-001"), "{context}: {body}");

            let elsewhere = queried(&server, "file.inFolder(\"memory/journal\")").await?;
            assert_eq!(left_out(&elsewhere), Vec::new(), "{context}: {elsewhere}");
        }
    }
    Ok(())
}

/// A base of notes over the whole of `memory`, the records among them, and one over the journal alone.
fn wider_bases(vault: &RecordVault) -> Result<(), BoxError> {
    for (name, folder) in [("all", "memory"), ("days", "memory/journal")] {
        vault.put(
            &format!("memory/{name}.base"),
            &format!("filters: file.inFolder(\"{folder}\")\nviews:\n- type: table\n  name: All\n  order: [id]\n"),
        )?;
        vault.put(&format!("memory/{name}.md"), &sidecar(0, ""))?;
    }
    Ok(())
}

fn entry(base: &str, unique: bool) -> Value {
    let mut arguments = json!({"path": base, "frontmatter": {"title": "New"}});
    if unique {
        arguments["unique_fields"] = json!(["title"]);
    }
    arguments
}

#[tokio::test]
async fn a_key_or_a_unique_field_is_never_settled_without_the_records_of_an_unreadable_base() -> Result<(), BoxError> {
    for declaration in [WITHOUT_NOTES, NOTES] {
        for trouble in TROUBLES {
            let context = format!("{trouble:?} {declaration}");
            let vault = library(declaration).await?;
            wider_bases(&vault)?;
            let _held = trouble.put(&vault)?;
            let server = server(&vault)?;

            for unique in [false, true] {
                let code = refused(&server, "base_record_create", entry("memory/all.base", unique)).await?;
                assert_eq!(code, trouble.code(), "{context} unique={unique}");
            }
            assert_eq!(vault.file("memory/all.md")?, sidecar(0, ""), "{context}");
            ok(&server, "base_record_create", entry("memory/days.base", true)).await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_lookup_over_more_than_one_base_names_each_base_it_left_out() -> Result<(), BoxError> {
    let vault = library(WITHOUT_NOTES).await?;
    wider_bases(&vault)?;
    Trouble::ColumnChanged.put(&vault)?;

    let body = ok(
        &server(&vault)?,
        "base_query",
        json!({"path": "memory/all.base", "ids": ["BOOK-001"]}),
    )
    .await?;

    assert_eq!(body["not_found"], json!(["BOOK-001"]), "{body}");
    assert_eq!(left_out(&body), named("records/column-changed"), "{body}");
    Ok(())
}

#[tokio::test]
async fn duplicate_ids_are_not_passed_while_a_base_in_scope_cannot_be_read() -> Result<(), BoxError> {
    for trouble in TROUBLES {
        let vault = library(WITHOUT_NOTES).await?;
        wider_bases(&vault)?;
        let _held = trouble.put(&vault)?;

        let report = structured(&server(&vault)?, "doctor", json!({})).await?;

        let check = report["checks"]
            .as_array()
            .and_then(|checks| checks.iter().find(|check| check["kind"] == "duplicate_ids"))
            .cloned()
            .ok_or("no duplicate id check")?;
        let message = check["message"].as_str().unwrap_or_default();
        assert_eq!(check["status"], "fail", "{trouble:?}: {check}");
        for base in ["memory/all.base", "memory/reading.base"] {
            assert!(message.contains(base), "{trouble:?}: {check}");
        }
    }
    Ok(())
}

async fn refused_findings(vault: &RecordVault) -> Result<Vec<Value>, BoxError> {
    let report = structured(&server(vault)?, "doctor", json!({})).await?;
    Ok(report["checks"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter(|check| check["kind"] == "record_base_refused")
        .cloned()
        .collect())
}

fn assert_names(found: &[Value], code: &str, bases: &[&str]) {
    assert_eq!(found.len(), bases.len(), "{found:?}");
    for base in bases {
        assert!(
            found.iter().any(|check| {
                let message = check["message"].as_str().unwrap_or_default();
                check["status"] == "fail"
                    && message.starts_with(&format!("{base}: "))
                    && message.contains(code)
                    && check["action"].as_str().is_some_and(|action| !action.is_empty())
            }),
            "{base} {code}: {found:?}"
        );
    }
}

#[tokio::test]
async fn doctor_names_a_base_whose_column_was_changed() -> Result<(), BoxError> {
    let vault = library(WITHOUT_NOTES).await?;
    Trouble::ColumnChanged.put(&vault)?;

    assert_names(
        &refused_findings(&vault).await?,
        "records/column-changed",
        &["memory/reading.base"],
    );
    Ok(())
}

#[tokio::test]
async fn doctor_names_each_base_that_shares_its_folder() -> Result<(), BoxError> {
    let vault = library(WITHOUT_NOTES).await?;
    vault.put("memory/again.base", "filters: file.inFolder(\"memory/reading\")\n")?;
    vault.put("memory/again.md", &sidecar(0, WITHOUT_NOTES))?;

    assert_names(
        &refused_findings(&vault).await?,
        "records/folder-shared",
        &["memory/again.base", "memory/reading.base"],
    );
    Ok(())
}

#[tokio::test]
async fn doctor_names_a_base_whose_files_cannot_be_used_whatever_the_database_is_like() -> Result<(), BoxError> {
    for trouble in [None, Some(Fault::Missing), Some(Fault::Damaged)] {
        let vault = library(WITHOUT_NOTES).await?;
        vault.put("memory/games.base", "filters: file.inFolder(\"memory/games\")\n")?;
        vault.put(
            "memory/games.md",
            &sidecar(0, &format!("{WITHOUT_NOTES}base_id: nope\n")),
        )?;
        if let Some(fault) = trouble {
            fault.put(&vault.database())?;
        }

        assert_names(
            &refused_findings(&vault).await?,
            "records/invalid-base-id",
            &["memory/games.base"],
        );
    }
    Ok(())
}

async fn remedy(vault: &RecordVault) -> Result<(String, String), BoxError> {
    let result = call(
        &server(vault)?,
        "fs_read_text_file",
        json!({"path": "memory/reading/book-001.md"}),
    )
    .await?;
    let body = result.structured_content.unwrap_or(Value::Null);
    let text = |field: &str| body[field].as_str().unwrap_or_default().to_owned();
    Ok((text("code"), text("remediation")))
}

/// Adds a second base with a record, so that the database holds more than the reading base.
async fn second_base(vault: &RecordVault) -> Result<(), BoxError> {
    vault.put("memory/games.base", "filters: file.inFolder(\"memory/games\")\n")?;
    vault.put("memory/games.md", &sidecar(0, WITHOUT_NOTES))?;
    let mut arguments = book("next");
    arguments["path"] = json!("memory/games.base");
    ok(&server(vault)?, "base_record_create", arguments).await?;
    Ok(())
}

#[tokio::test]
async fn a_damaged_database_stays_damaged_without_the_base_id_and_the_remedy_says_so() -> Result<(), BoxError> {
    let vault = library(WITHOUT_NOTES).await?;
    Fault::Damaged.put(&vault.database())?;
    let (_, before) = remedy(&vault).await?;

    strip(&vault, "memory/reading.md", "base_id:")?;

    let (code, _) = remedy(&vault).await?;
    assert_eq!(code, "records/database-damaged");
    assert!(before.contains("Removing base_id does not"), "{before}");
    Ok(())
}

#[tokio::test]
async fn a_missing_database_stays_lost_while_another_base_holds_an_id_and_the_remedy_says_so() -> Result<(), BoxError> {
    let vault = library(WITHOUT_NOTES).await?;
    second_base(&vault).await?;
    Fault::Missing.put(&vault.database())?;
    let (_, before) = remedy(&vault).await?;

    strip(&vault, "memory/reading.md", "base_id:")?;

    let (code, _) = remedy(&vault).await?;
    assert_eq!(code, "records/database-missing");
    assert!(
        before.contains("base_id from the sidecar of every sqlite base"),
        "{before}"
    );
    Ok(())
}

#[tokio::test]
async fn records_registered_at_a_bases_path_are_taken_up_again_and_the_remedy_does_not_promise_otherwise()
-> Result<(), BoxError> {
    let vault = library(WITHOUT_NOTES).await?;
    let held = vault.file("memory/reading.md")?;

    let result = call(
        &server(&vault)?,
        "fs_write_file",
        json!({"path": "memory/reading.md", "content": sidecar(2, WITHOUT_NOTES)}),
    )
    .await?;

    let body = result.structured_content.unwrap_or(Value::Null);
    assert_eq!(body["code"], "records/base-id-changed", "{body}");
    let told = body["remediation"].as_str().unwrap_or_default();
    assert!(told.contains("delete the records"), "{told}");
    assert_eq!(vault.file("memory/reading.md")?, held);
    strip(&vault, "memory/reading.md", "base_id:")?;
    ok(
        &server(&vault)?,
        "fs_read_text_file",
        json!({"path": "memory/reading/book-001.md"}),
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn file_times_are_in_utc_for_records_as_for_notes() -> Result<(), BoxError> {
    let vault = RecordVault::declared(WITHOUT_NOTES)?;
    vault.put(JOURNAL, "A day.\n")?;
    let mut config = vault.configured()?;
    config.server.timezone = Some("Australia/Sydney".to_owned());
    let server = ContextOsServer::try_from(config)?;
    ok(&server, "base_record_create", book("next")).await?;

    let definition = json!({"filters": "file.inFolder(\"memory\") && file.basename != \"index\"",
        "order": ["file.path", "file.mtime", "file.ctime"]});
    let body = ok(
        &server,
        "base_query",
        json!({"definition": definition, "format": "json"}),
    )
    .await?;

    let rows: Vec<Value> = serde_json::from_str(body["content"].as_str().ok_or("no content")?)?;
    for path in [JOURNAL, "memory/reading/book-001.md"] {
        let row = rows
            .iter()
            .find(|row| row["file.path"] == path)
            .ok_or_else(|| format!("no row for {path} in {rows:?}"))?;
        for property in ["file.mtime", "file.ctime"] {
            // A file system that keeps no creation time gives a note none.
            if let Some(time) = row[property].as_str() {
                assert!(time.ends_with("+00:00:00"), "{path} {property}: {time}");
            } else {
                assert_eq!((path, property), (JOURNAL, "file.ctime"), "{row}");
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_link_by_id_is_not_resolved_without_the_records_of_an_unreadable_base() -> Result<(), BoxError> {
    let vault = library(WITHOUT_NOTES).await?;
    vault.put("memory/all.base", "filters: file.inFolder(\"memory\")\n")?;
    vault.put(
        "memory/all.md",
        "---\nkey_format: FILEPATH\nlast_id: 0\nlast_create: t0\nlast_update: t0\nlink_fields:\n  related: {}\n---\n",
    )?;
    vault.put("memory/journal/next.md", "---\nid: DAY-002\n---\n")?;
    let _held = Trouble::ColumnChanged.put(&vault)?;

    let code = refused(
        &server(&vault)?,
        "frontmatter_link",
        json!({"path": "memory/journal/next.md",
            "operations": [{"op": "add", "field": "related", "target": "DAY-001"}]}),
    )
    .await?;

    assert_eq!(code, "records/column-changed");
    assert_eq!(vault.file("memory/journal/next.md")?, "---\nid: DAY-002\n---\n");
    Ok(())
}

#[tokio::test]
async fn a_write_into_the_folder_of_an_unreadable_base_leaves_its_index_as_it_is() -> Result<(), BoxError> {
    let (vault, edited) = indexed(WITHOUT_NOTES).await?;
    let _held = Trouble::Database(Fault::Damaged).put(&vault)?;

    // Not named as a record is, so it is an ordinary file, whose writing brings the indexes above it up to date.
    ok(
        &server(&vault)?,
        "fs_write_file",
        json!({"path": "memory/reading/cover.txt", "content": "A cover."}),
    )
    .await?;

    assert_eq!(vault.file(INDEX)?, edited);
    Ok(())
}
