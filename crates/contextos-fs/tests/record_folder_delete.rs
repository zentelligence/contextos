//! Deleting a folder of records: the store is dealt with last, so a folder that cannot be taken away costs no record,
//! and one that cannot be fully removed afterwards is reported as the deletion it is.

mod record_support;

use std::path::PathBuf;

use record_support::{TestResult, Vault, code, tool};

const FOLDER: &str = "memory/readings/2026";
const RECORD: &str = "memory/readings/2026/r-001.md";

fn vault() -> Result<Vault, Box<dyn std::error::Error>> {
    let vault = Vault::new()?;
    vault.records.seed(RECORD, "state: next\n");
    vault.file("memory/readings/2026/scan.pdf", "scan")?;
    Ok(vault)
}

/// The names in `folder`, in order.
fn names(folder: &std::path::Path) -> std::io::Result<Vec<String>> {
    let mut names = std::fs::read_dir(folder)?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

fn delete(
    vault: &Vault,
) -> Result<contextos_core::PipelineResult<contextos_core::DeleteOutcome>, Box<dyn std::error::Error>> {
    Ok(vault.service.delete_path(&contextos_core::DeleteMutation {
        path: vault.path(FOLDER)?,
        mode: contextos_core::DeleteMode::HardRecursive,
        origin: tool(),
    })?)
}

#[test]
fn the_folder_is_out_of_the_way_under_a_hidden_name_when_its_records_are_removed() -> TestResult {
    let vault = vault()?;
    let parent = vault.disk("memory/readings");
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed = std::sync::Arc::clone(&seen);
    vault.records.before_folder_delete(move || {
        if let Ok(mut observed) = observed.lock() {
            *observed = names(&parent).unwrap_or_default();
        }
    });

    let deleted = delete(&vault)?;

    let seen = seen.lock().map(|seen| seen.clone()).unwrap_or_default();
    assert!(
        matches!(seen.as_slice(), [aside] if aside.starts_with(".tmp")),
        "{seen:?}"
    );
    assert_eq!(names(&vault.disk("memory/readings"))?, [] as [String; 0]);
    assert_eq!(vault.records.paths(), [] as [String; 0]);
    assert_eq!(deleted.warnings, []);
    assert!(deleted.event.is_some());
    Ok(())
}

#[test]
fn a_store_that_refuses_leaves_the_folder_where_it_was() -> TestResult {
    let vault = vault()?;
    vault.records.refuse_mutations();

    let refused = delete(&vault).map(|_| ());

    assert_eq!(code(refused), Some("records/database-busy"));
    assert_eq!(names(&vault.disk("memory/readings"))?, ["2026"]);
    assert_eq!(names(&vault.disk(FOLDER))?, ["scan.pdf"]);
    assert_eq!(vault.records.paths(), [RECORD]);
    Ok(())
}

#[test]
fn a_folder_that_cannot_be_put_back_after_a_refusal_is_named_where_it_now_is() -> TestResult {
    let vault = vault()?;
    vault.records.refuse_folder_delete();
    // Something made at the folder's path while it was set aside is never renamed over.
    let taken = vault.disk(FOLDER);
    vault.records.before_folder_delete(move || {
        let _ = std::fs::create_dir(&taken);
    });

    let Err(refused) = delete(&vault).map(|_| ()) else {
        return Err("the deletion was not refused".into());
    };

    let parent = vault.disk("memory/readings");
    let aside = names(&parent)?
        .into_iter()
        .find(|name| name.starts_with(".tmp"))
        .ok_or("no folder is set aside")?;
    let now: PathBuf = parent.join(aside).join("2026").components().collect();
    assert!(refused.to_string().contains(&now.display().to_string()), "{refused}");
    assert_eq!(names(&now)?, ["scan.pdf"]);
    assert_eq!(vault.records.paths(), [RECORD]);
    Ok(())
}

#[test]
fn records_that_cannot_be_told_with_the_folder_aside_are_removed_with_it_in_place() -> TestResult {
    let vault = vault()?;
    vault.records.needs(vault.disk(FOLDER));

    let deleted = delete(&vault)?;

    assert_eq!(vault.records.paths(), [] as [String; 0]);
    assert_eq!(names(&vault.disk("memory/readings"))?, [] as [String; 0]);
    assert_eq!(deleted.warnings, []);
    Ok(())
}

/// Permissions stand in for what keeps a folder from being removed: a file held open, or marked immutable. A
/// directory its owner cannot write to, though others may, passes for writable and is not.
#[cfg(unix)]
mod refused_by_the_disk {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use super::*;

    fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }

    #[test]
    fn a_folder_that_cannot_be_moved_costs_no_record() -> TestResult {
        let vault = vault()?;
        let parent = vault.disk("memory/readings");
        set_mode(&parent, 0o575)?;

        let refused = delete(&vault).map(|_| ());
        set_mode(&parent, 0o755)?;

        assert_eq!(code(refused), Some("io/delete"));
        assert_eq!(vault.records.paths(), [RECORD]);
        assert_eq!(names(&vault.disk(FOLDER))?, ["scan.pdf"]);
        Ok(())
    }

    #[test]
    fn a_folder_left_behind_once_its_records_are_gone_is_a_warning_that_names_it() -> TestResult {
        let vault = vault()?;
        vault.file("memory/readings/2026/held/locked.pdf", "locked")?;
        set_mode(&vault.disk("memory/readings/2026/held"), 0o575)?;

        let deleted = delete(&vault);
        let left = names(&vault.disk("memory/readings"))?;
        for aside in &left {
            let readings = vault.disk("memory/readings").join(aside);
            for held in ["held", "2026/held"].map(|held| readings.join(held)) {
                if held.is_dir() {
                    set_mode(&held, 0o755)?;
                }
            }
        }
        let deleted = deleted?;

        assert_eq!(vault.records.paths(), [] as [String; 0]);
        assert!(deleted.value.deleted && deleted.event.is_some());
        let [aside] = left.as_slice() else {
            return Err(format!("one folder should be left: {left:?}").into());
        };
        let [warning] = deleted.warnings.as_slice() else {
            return Err(format!("one warning: {:?}", deleted.warnings).into());
        };
        assert_eq!(warning.code, "records/folder-left");
        assert!(
            warning.message.contains(&format!("memory/readings/{aside}/2026")),
            "{}",
            warning.message
        );
        Ok(())
    }

    #[test]
    fn a_folder_keeping_a_note_that_is_not_the_record_stays_in_place_and_is_named() -> TestResult {
        let vault = vault()?;
        vault.file(RECORD, "written by hand\n")?;
        vault.records.assign(RECORD, contextos_core::NoteCustody::Foreign);
        vault.file("memory/readings/2026/held/locked.pdf", "locked")?;
        set_mode(&vault.disk("memory/readings/2026/held"), 0o575)?;

        let deleted = delete(&vault);
        set_mode(&vault.disk("memory/readings/2026/held"), 0o755)?;
        let deleted = deleted?;

        assert_eq!(names(&vault.disk("memory/readings"))?, ["2026"]);
        assert_eq!(fs::read_to_string(vault.disk(RECORD))?, "written by hand\n");
        assert_eq!(deleted.warnings.len(), 1);
        assert!(deleted.warnings[0].message.contains(FOLDER));
        Ok(())
    }
}
