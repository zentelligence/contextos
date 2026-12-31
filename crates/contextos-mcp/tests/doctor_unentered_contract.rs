//! A folder of a vault that the server cannot enter does not stop `doctor`: every check still reports, each one that
//! could not look there says so and names the folder rather than passing, and `doctor_resolve` changes nothing in a
//! vault it could not wholly see.
#![cfg(unix)]

mod support;

use std::io::{Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use contextos_mcp::{ContextOsServer, resolve_for_cli};
use contextos_search::{DEFAULT_WRITE_WAIT, GraphBackend, LinkGraph, LinkGraphConfig};
use serde_json::{Value, json};
use support::projection_doctor::{checks_of_kind, doctor, doctor_resolve, projection_kinds, snapshot};
use support::projection_world::{ProjectionWorld, agent};
use support::record_notes::{WITHOUT_NOTES, server};
use support::record_vault::{BoxError, READING_BASE, RecordVault, TEMPLATE, book, ok, sidecar};

/// The checks of a managed vault that look through its folders.
const LOOKING: [&str; 6] = [
    "vault_access",
    "managed_indexes",
    "frontmatter",
    "duplicate_ids",
    "record_conformance",
    "link_integrity",
];

/// A folder closed for as long as this lives, so that a failing test can still remove its vault.
struct Closed(PathBuf);

impl Closed {
    /// Closes `folder` to `mode`, returning `None` when that does not keep this process out, as it cannot keep root.
    fn to(folder: PathBuf, mode: u32) -> Result<Option<Self>, BoxError> {
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode))?;
        let kept_out = std::fs::read_dir(&folder).is_err() || std::fs::metadata(folder.join(".")).is_err();
        let closed = Self(folder);
        Ok(kept_out.then_some(closed))
    }
}

impl Drop for Closed {
    fn drop(&mut self) {
        // A folder that could not be opened again only leaves a temporary vault behind.
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

/// A vault with a note in the folder `shut`, to be closed.
fn vault() -> Result<RecordVault, BoxError> {
    let vault = RecordVault::empty()?;
    vault.put("shut/note.md", "# A note\n")?;
    vault.put("memory/open.md", "# Another\n")?;
    Ok(vault)
}

fn the<'a>(report: &'a Value, kind: &str) -> Result<&'a Value, BoxError> {
    match checks_of_kind(report, kind)[..] {
        [check] => Ok(check),
        ref found => Err(format!("{} {kind} checks in {report}", found.len()).into()),
    }
}

fn message(check: &Value) -> &str {
    check["message"].as_str().unwrap_or_default()
}

/// Asserts `kind` did not pass, says it could not look in `folder`, and offers nothing to be done unasked.
fn assert_unseen(report: &Value, kind: &str, folder: &str) -> Result<(), BoxError> {
    let check = the(report, kind)?;
    assert_eq!(check["status"], json!("fail"), "{kind}: {check}");
    assert!(
        message(check).contains(&format!("not checked: {folder}, which cannot be entered")),
        "{kind}: {check}"
    );
    assert_eq!(check["auto_fixable"], json!(false), "{kind}: {check}");
    Ok(())
}

#[tokio::test]
async fn every_check_still_reports_and_those_that_could_not_look_name_the_folder() -> Result<(), BoxError> {
    // Neither entered nor listed, and listed but not entered.
    for mode in [0o000, 0o444] {
        let vault = vault()?;
        let server = server(&vault)?;
        ok(&server, "vault_index_rebuild", json!({"path": "."})).await?;
        let whole = doctor(&server).await?;
        let Some(_closed) = Closed::to(vault.path("shut"), mode)? else {
            return Ok(());
        };

        let report = doctor(&server).await?;

        let kinds = |report: &Value| -> Vec<Value> {
            report["checks"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|check| check["kind"].clone())
                .collect()
        };
        // With no record database, a base of records could also have left its sidecar where it cannot be looked for.
        let mut expected = kinds(&whole);
        if mode == 0o000 {
            expected.push(json!("record_sidecar_stranded"));
        }
        assert_eq!(kinds(&report), expected, "{mode:o}: {report}");
        if mode == 0o000 {
            assert_unseen(&report, "record_sidecar_stranded", "shut")?;
        }
        for kind in LOOKING {
            assert_eq!(the(&whole, kind)?["status"], json!("pass"), "{mode:o} {kind}: {whole}");
            assert_unseen(&report, kind, "shut")?;
        }
        for kind in ["configuration", "team_config", "fence_vocabulary", "git_recovery"] {
            assert_eq!(the(&report, kind)?, the(&whole, kind)?, "{mode:o} {kind}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn what_is_wrong_where_the_checks_can_look_is_still_reported() -> Result<(), BoxError> {
    let vault = vault()?;
    vault.put("memory/broken.md", "---\nid: [\n---\n")?;
    vault.put("memory/one.base", "filters: file.inFolder(\"memory/one\")\n")?;
    for name in ["a", "b"] {
        vault.put(&format!("memory/one/{name}.md"), "---\nid: A-1\n---\n")?;
    }
    let server = server(&vault)?;
    let Some(_closed) = Closed::to(vault.path("shut"), 0o000)? else {
        return Ok(());
    };

    let report = doctor(&server).await?;

    for (kind, found) in [("frontmatter", "memory/broken.md"), ("duplicate_ids", "A-1")] {
        assert_unseen(&report, kind, "shut")?;
        assert!(message(the(&report, kind)?).contains(found), "{kind}: {report}");
    }
    Ok(())
}

#[tokio::test]
async fn a_base_of_records_whose_files_cannot_be_looked_at_is_named_with_its_refusal() -> Result<(), BoxError> {
    let vault = RecordVault::empty()?;
    vault.put("templates/reading.md", TEMPLATE)?;
    vault.put("shelf/reading.base", READING_BASE)?;
    vault.put("shelf/reading.md", &sidecar(0, WITHOUT_NOTES))?;
    let server = server(&vault)?;
    let mut request = book("next");
    request["path"] = json!("shelf/reading.base");
    ok(&server, "base_record_create", request).await?;
    let Some(_closed) = Closed::to(vault.path("shelf"), 0o000)? else {
        return Ok(());
    };

    let report = doctor(&server).await?;

    let refused = the(&report, "record_base_refused")?;
    assert_eq!(refused["status"], json!("fail"), "{refused}");
    assert!(
        message(refused).contains("shelf/reading.base") && message(refused).contains("records/invalid-declaration"),
        "{refused}"
    );
    assert_unseen(&report, "vault_access", "shelf")?;
    Ok(())
}

#[tokio::test]
async fn a_server_started_with_the_folder_closed_reports_as_fully() -> Result<(), BoxError> {
    let vault = vault()?;
    let Some(_closed) = Closed::to(vault.path("shut"), 0o000)? else {
        return Ok(());
    };

    let report = doctor(&server(&vault)?).await?;

    assert_unseen(&report, "vault_access", "shut")?;
    Ok(())
}

#[tokio::test]
async fn a_folder_the_checks_need_that_cannot_be_entered_is_said_not_to_have_been_checked() -> Result<(), BoxError> {
    for (folder, kind) in [
        (".contextos", "team_config"),
        (".contextos", "fence_vocabulary"),
        ("registry/workflows", "team_config"),
        ("memory/events", "event_unreadable"),
    ] {
        let vault = vault()?;
        vault.put(&format!("{folder}/note.md"), "# A note\n")?;
        let server = server(&vault)?;
        let Some(_closed) = Closed::to(vault.path(folder), 0o000)? else {
            return Ok(());
        };

        let report = doctor(&server).await?;

        assert_unseen(&report, kind, folder)?;
    }
    Ok(())
}

#[tokio::test]
async fn doctor_resolve_changes_nothing_in_a_vault_it_could_not_wholly_see() -> Result<(), BoxError> {
    let vault = vault()?;
    let mut config = vault.configured()?;
    config.vaults[0].git.enabled = true;
    let server = ContextOsServer::try_from(config.clone())?;
    // A stale index and a repository to make, both of which would otherwise be done unasked.
    ok(&server, "vault_index_rebuild", json!({"path": "."})).await?;
    vault.put("memory/added.md", "# Added\n")?;
    if vault.path(".git").exists() {
        std::fs::remove_dir_all(vault.path(".git"))?;
    }
    let Some(closed) = Closed::to(vault.path("shut"), 0o000)? else {
        return Ok(());
    };
    let before = std::fs::read(vault.path("memory/index.md"))?;

    for dry_run in [true, false] {
        let result = doctor_resolve(&server, dry_run).await?;

        assert_eq!(result["outcomes"], json!([]), "{dry_run}: {result}");
        for kind in ["managed_indexes", "git_recovery"] {
            assert_unseen(&result["report"], kind, "shut")?;
        }
    }
    let command_line = resolve_for_cli(config).await?;
    assert!(command_line.outcomes.is_empty(), "{:?}", command_line.outcomes);
    assert_eq!(std::fs::read(vault.path("memory/index.md"))?, before);
    drop(closed);
    assert_eq!(std::fs::read(vault.path("memory/index.md"))?, before);

    let result = doctor_resolve(&server, false).await?;
    assert_ne!(
        result["outcomes"],
        json!([]),
        "opened again, both are resolved: {result}"
    );
    Ok(())
}

#[tokio::test]
async fn a_damaged_store_is_left_as_it_is_while_the_vault_cannot_be_wholly_seen() -> Result<(), BoxError> {
    let vault = vault()?;
    let notes: Vec<(String, String, Vec<_>)> = (0..500)
        .map(|number| {
            let name = format!("note-{number}-with-a-long-enough-name-to-grow-the-store-file.md");
            (
                name,
                format!("Note {number}, with a title long enough to grow it too"),
                Vec::new(),
            )
        })
        .collect();
    let store = vault.path(".contextos/graph");
    LinkGraph::try_from(LinkGraphConfig {
        store_directory: store.clone(),
        backend: GraphBackend::Sqlite,
        write_wait: DEFAULT_WRITE_WAIT,
    })?
    .rebuild(&notes)?;
    // Damaged underneath a running server, as a store is found to be.
    let server = ContextOsServer::try_from(support::scoped_config(vec![vault.vault.path().to_path_buf()])?)?;
    let file = store.join("graph.sqlite3");
    let middle = std::fs::metadata(&file)?.len() / 2;
    let mut held = std::fs::OpenOptions::new().write(true).open(&file)?;
    held.seek(SeekFrom::Start(middle))?;
    held.write_all(&[0xFF; 4096])?;
    drop(held);
    let damaged = doctor(&server).await?;
    assert_eq!(
        the(&damaged, "link_graph_store")?["auto_fixable"],
        json!(true),
        "{damaged}"
    );
    let Some(_closed) = Closed::to(vault.path("shut"), 0o000)? else {
        return Ok(());
    };

    let result = doctor_resolve(&server, false).await?;

    assert_eq!(result["outcomes"], json!([]), "{result}");
    let check = the(&result["report"], "link_graph_store")?;
    assert_eq!(check["auto_fixable"], json!(false), "{check}");
    assert!(message(check).contains("index/corrupt"), "{check}");
    let action = check["action"].as_str().unwrap_or_default();
    assert!(action.contains("while shut cannot be entered"), "{check}");
    Ok(())
}

#[tokio::test]
async fn nothing_projected_is_withdrawn_or_rewritten_while_its_definitions_cannot_be_looked_at() -> Result<(), BoxError>
{
    for folder in ["registry", "registry/agents"] {
        let world = ProjectionWorld::new(1)?;
        world.install_hosts()?;
        world.write_vault(0, "registry/agents/reviewer.md", &agent("Review it."))?;
        let server = world.projecting_server()?;
        // A hand edit, which would be put back from the definition.
        std::fs::write(world.claude_agent("reviewer"), "edited by hand\n")?;
        let Some(_closed) = Closed::to(world.vault(0).join(folder), 0o000)? else {
            return Ok(());
        };
        let home = world.home().join(".claude");
        let before = snapshot(&home)?;

        let report = doctor(&server).await?;
        let result = doctor_resolve(&server, false).await?;

        assert_unseen(&report, "vault_access", folder)?;
        assert!(projection_kinds(&report).is_empty(), "{folder}: {report}");
        assert_eq!(result["outcomes"], json!([]), "{folder}: {result}");
        assert_eq!(snapshot(&home)?, before, "{folder}");
    }
    Ok(())
}
