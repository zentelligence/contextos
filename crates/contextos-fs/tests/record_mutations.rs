mod record_support;

use contextos_core::{AppendMutation, CreateDirectoryMutation, DeleteMode, NoteCustody, Origin};
use contextos_fs::{EditFileRequest, FsError, ServerOwnedFolder, TextEdit};
use record_support::{TestResult, Vault, code, hash, tool};

const RECORD: &str = "memory/readings/2026/r-001.md";
const TEXT: &str = "state: next\n";

fn seeded() -> Result<Vault, Box<dyn std::error::Error>> {
    let vault = Vault::new()?;
    vault.records.seed(RECORD, TEXT);
    Ok(vault)
}

fn failure<T>(result: Result<T, FsError>) -> Option<&'static str> {
    result.err().map(|error| error.code())
}

#[test]
fn writing_a_new_record_path_creates_a_record_and_no_file() -> TestResult {
    let vault = Vault::new()?;

    let outcome = vault.write(RECORD, "state: next", None)?;

    assert!(outcome.created);
    assert_eq!(outcome.content_hash, hash("state: next\n"));
    assert_eq!(vault.records.text(RECORD).as_deref(), Some("state: next\n"));
    assert!(!vault.disk("memory").exists());
    Ok(())
}

#[test]
fn overwriting_a_record_follows_the_conflict_rules_of_a_file() -> TestResult {
    let vault = seeded()?;

    assert_eq!(
        failure(vault.write(RECORD, "new", None)),
        Some("io/expected-hash-required")
    );
    assert_eq!(
        failure(vault.write(RECORD, "new", Some(hash("stale")))),
        Some("io/conflict")
    );
    assert_eq!(
        failure(vault.write("memory/readings/absent.md", "new", Some(hash("stale")))),
        Some("io/conflict")
    );
    assert_eq!(vault.records.text(RECORD).as_deref(), Some(TEXT));

    let outcome = vault.write(RECORD, "new\n", Some(hash(TEXT)))?;
    assert!(!outcome.created);
    assert_eq!(vault.records.text(RECORD).as_deref(), Some("new\n"));
    Ok(())
}

#[test]
fn a_forced_write_replaces_a_record_without_a_hash() -> TestResult {
    let vault = seeded()?;

    vault.service.write_file(&contextos_core::WriteMutation {
        path: vault.path(RECORD)?,
        content: "forced\n".to_owned().into(),
        expected_hash: None,
        force: true,
        origin: tool(),
    })?;

    assert_eq!(vault.records.text(RECORD).as_deref(), Some("forced\n"));
    Ok(())
}

#[test]
fn a_store_refusal_keeps_its_own_code_and_remediation() -> TestResult {
    let vault = seeded()?;
    vault.records.refuse_mutations();

    let error = vault.write(RECORD, "new", Some(hash(TEXT))).err().ok_or("accepted")?;

    assert_eq!(error.code(), "records/database-busy");
    assert_eq!(error.remediation(), "Retry once the other process has finished.");
    Ok(())
}

#[test]
fn binary_content_cannot_become_a_record() -> TestResult {
    let vault = Vault::new()?;

    let result = vault.service.write_file(&contextos_core::WriteMutation {
        path: vault.path(RECORD)?,
        content: vec![0_u8, 159].into(),
        expected_hash: None,
        force: false,
        origin: tool(),
    });

    assert_eq!(failure(result), Some("records/binary-content"));
    assert_eq!(vault.records.paths(), Vec::<String>::new());
    Ok(())
}

#[test]
fn a_file_with_no_record_in_a_record_path_is_not_overwritten_by_a_record() -> TestResult {
    let vault = Vault::new()?;
    vault.file("memory/readings/hand.md", "by hand")?;

    let written = vault.write("memory/readings/hand.md", "new", Some(hash("by hand")));

    assert_eq!(failure(written), Some("records/unrecorded-file"));
    assert_eq!(vault.records.paths(), Vec::<String>::new());
    assert_eq!(
        std::fs::read_to_string(vault.disk("memory/readings/hand.md"))?,
        "by hand"
    );
    Ok(())
}

#[test]
fn nothing_can_be_created_beneath_a_record_or_over_a_record_folder() -> TestResult {
    let vault = seeded()?;
    let beneath = format!("{RECORD}/child.md");

    assert_eq!(failure(vault.write(&beneath, "x", None)), Some("path/not-a-directory"));
    let directory = vault.service.create_directory(&CreateDirectoryMutation {
        path: vault.path(RECORD)?,
        origin: tool(),
    });
    assert_eq!(failure(directory), Some("path/not-a-directory"));
    assert_eq!(
        failure(vault.write("memory/readings/2026", "x", None)),
        Some("io/filesystem")
    );
    assert!(!vault.disk("memory").exists());
    Ok(())
}

#[test]
fn creating_a_folder_that_records_already_imply_creates_nothing() -> TestResult {
    let vault = seeded()?;

    let result = vault.service.create_directory(&CreateDirectoryMutation {
        path: vault.path("memory/readings")?,
        origin: tool(),
    })?;

    assert!(!result.value.created);
    assert!(result.event.is_none());
    Ok(())
}

#[test]
fn editing_and_appending_change_the_record() -> TestResult {
    let vault = seeded()?;

    let edited = vault.service.edit_file(&EditFileRequest {
        path: vault.path(RECORD)?,
        edits: vec![TextEdit {
            old_text: "next".to_owned(),
            new_text: "done".to_owned(),
        }],
        dry_run: false,
        expected_hash: None,
        force: false,
        origin: tool(),
    })?;
    assert_eq!(edited.content_hash, hash("state: done\n"));

    let appended = vault.service.append_file(&AppendMutation {
        path: vault.path(RECORD)?,
        preamble: "# Log\n".to_owned(),
        content: "more\n".to_owned(),
        origin: tool(),
    })?;
    assert_eq!((appended.value.bytes_appended, appended.value.created), (5, false));
    assert_eq!(vault.records.text(RECORD).as_deref(), Some("state: done\nmore\n"));

    let started = vault.service.append_file(&AppendMutation {
        path: vault.path("memory/readings/new.md")?,
        preamble: "# Log\n".to_owned(),
        content: "first\n".to_owned(),
        origin: tool(),
    })?;
    assert_eq!((started.value.bytes_appended, started.value.created), (12, true));
    assert_eq!(
        vault.records.text("memory/readings/new.md").as_deref(),
        Some("# Log\nfirst\n")
    );
    Ok(())
}

#[test]
fn a_record_moves_within_its_store_taking_its_generated_note() -> TestResult {
    let vault = seeded()?;
    vault.file(RECORD, "generated")?;

    vault.rename(RECORD, "memory/readings/2027/r-009.md")?;

    assert_eq!(vault.records.paths(), ["memory/readings/2027/r-009.md"]);
    assert!(!vault.disk(RECORD).exists());
    assert_eq!(
        std::fs::read_to_string(vault.disk("memory/readings/2027/r-009.md"))?,
        "generated"
    );
    Ok(())
}

#[test]
fn a_refused_record_move_leaves_the_generated_note_where_it_was() -> TestResult {
    let vault = seeded()?;
    vault.file(RECORD, "generated")?;
    vault.records.refuse_mutations();

    let moved = vault.rename(RECORD, "memory/readings/r-009.md");

    assert_eq!(code(moved), Some("records/database-busy"));
    assert_eq!(std::fs::read_to_string(vault.disk(RECORD))?, "generated");
    assert!(!vault.disk("memory/readings/r-009.md").exists());
    Ok(())
}

#[test]
fn moves_with_no_agreed_meaning_are_refused_before_anything_changes() -> TestResult {
    let vault = seeded()?;
    vault.file("plain.md", "plain")?;
    vault.file("loose/note.md", "loose")?;
    vault.file("memory/readings/hand.md", "by hand")?;

    for (from, to) in [
        (RECORD, "elsewhere/r-001.md"),
        (RECORD, "memory/other/r-001.md"),
        ("plain.md", "memory/readings/plain.md"),
        ("memory/readings/hand.md", "memory/readings/hand-2.md"),
        ("loose", "memory/readings/loose"),
        ("memory/readings", "elsewhere"),
        ("memory/readings/2026", "memory/readings/2026/again"),
    ] {
        assert_eq!(
            code(vault.rename(from, to)),
            Some("records/move-unsupported"),
            "{from} to {to}"
        );
    }

    assert_eq!(vault.records.paths(), [RECORD]);
    assert!(vault.disk("plain.md").exists() && vault.disk("loose/note.md").exists());
    assert!(!vault.disk("elsewhere").exists());
    Ok(())
}

#[test]
fn a_folder_of_records_moves_with_the_files_no_store_claims() -> TestResult {
    let vault = seeded()?;
    vault.file("memory/readings/2026/index.md", "index")?;
    vault.file("memory/readings/2026/deep/photo.png", "png")?;

    vault.rename("memory/readings/2026", "memory/readings/2025")?;

    assert_eq!(vault.records.paths(), ["memory/readings/2025/r-001.md"]);
    assert!(vault.disk("memory/readings/2025/index.md").exists());
    assert!(vault.disk("memory/readings/2025/deep/photo.png").exists());
    assert!(!vault.disk("memory/readings/2026").exists());
    Ok(())
}

#[test]
fn a_folder_holding_a_file_its_store_claims_but_does_not_know_does_not_move() -> TestResult {
    let vault = seeded()?;
    vault.file("memory/readings/2026/r-002.md", "by hand")?;

    let moved = vault.rename("memory/readings/2026", "memory/readings/2025");

    assert_eq!(code(moved), Some("records/move-unsupported"));
    assert_eq!(vault.records.paths(), [RECORD]);
    assert!(vault.disk("memory/readings/2026/r-002.md").exists());
    Ok(())
}

#[test]
fn a_record_move_never_replaces_what_is_at_the_destination() -> TestResult {
    let vault = seeded()?;
    vault.records.seed("memory/readings/taken.md", "t\n");
    vault.records.seed("memory/readings/2025/r.md", "r\n");
    vault.file("memory/readings/file.md", "file")?;

    for (from, to) in [
        (RECORD, "memory/readings/taken.md"),
        (RECORD, "memory/readings/file.md"),
        ("memory/readings/2026", "memory/readings/2025"),
    ] {
        assert_eq!(
            code(vault.rename(from, to)),
            Some("io/destination-exists"),
            "{from} to {to}"
        );
    }
    assert_eq!(vault.records.paths().len(), 3);
    Ok(())
}

#[test]
fn a_folder_of_records_moves_with_its_generated_notes() -> TestResult {
    let vault = seeded()?;
    vault.records.seed("memory/readings/2026/r-002.md", "two\n");
    vault.file(RECORD, "generated")?;

    vault.rename("memory/readings/2026", "memory/readings/2025")?;

    assert_eq!(
        vault.records.paths(),
        ["memory/readings/2025/r-001.md", "memory/readings/2025/r-002.md"]
    );
    assert!(vault.disk("memory/readings/2025/r-001.md").exists());
    assert!(!vault.disk("memory/readings/2026").exists());
    Ok(())
}

#[test]
fn deleting_a_record_removes_it_and_its_generated_note() -> TestResult {
    let vault = seeded()?;
    vault.file(RECORD, "generated")?;

    let outcome = vault.delete(RECORD, DeleteMode::Hard)?;

    assert!(outcome.deleted && !outcome.trashed);
    assert_eq!(vault.records.paths(), Vec::<String>::new());
    assert!(!vault.disk(RECORD).exists());
    Ok(())
}

#[test]
fn a_folder_holding_only_records_is_not_empty() -> TestResult {
    let vault = seeded()?;

    for mode in [DeleteMode::Hard, DeleteMode::Trash] {
        assert_eq!(
            code(vault.delete("memory/readings/2026", mode)),
            Some("io/directory-not-empty")
        );
    }
    assert_eq!(vault.records.paths(), [RECORD]);
    Ok(())
}

#[test]
fn a_recursive_delete_removes_records_and_files_below_a_folder() -> TestResult {
    let vault = seeded()?;
    vault.records.seed("memory/other/keep.md", "k\n");
    vault.file("memory/readings/notes.txt", "n")?;

    vault.delete("memory/readings", DeleteMode::HardRecursive)?;

    assert_eq!(vault.records.paths(), ["memory/other/keep.md"]);
    assert!(!vault.disk("memory/readings").exists());
    vault.delete("memory/other", DeleteMode::HardRecursive)?;
    assert_eq!(vault.records.paths(), Vec::<String>::new());
    Ok(())
}

#[test]
fn files_the_store_looks_after_outlast_the_deletion_of_their_records() -> TestResult {
    let vault = seeded()?;
    vault.records.seed("memory/readings/deep/other.md", "o\n");
    vault.file(RECORD, "note")?;
    vault.file("memory/readings/deep/other.md", "someone else's")?;
    vault.file("memory/readings/notes.txt", "n")?;
    vault.records.assign(RECORD, NoteCustody::Generated);
    vault
        .records
        .assign("memory/readings/deep/other.md", NoteCustody::Foreign);

    vault.delete("memory/readings", DeleteMode::HardRecursive)?;

    assert_eq!(vault.records.paths(), Vec::<String>::new());
    assert!(vault.disk(RECORD).exists());
    assert!(vault.disk("memory/readings/deep/other.md").exists());
    assert!(!vault.disk("memory/readings/notes.txt").exists());
    Ok(())
}

#[test]
fn a_foreign_file_at_a_record_path_stays_when_the_record_is_moved_or_deleted() -> TestResult {
    let vault = seeded()?;
    vault.records.seed("memory/readings/two.md", "t\n");
    vault.file(RECORD, "mine")?;
    vault.file("memory/readings/two.md", "mine")?;
    vault.records.assign(RECORD, NoteCustody::Foreign);
    vault.records.assign("memory/readings/two.md", NoteCustody::Foreign);

    vault.rename(RECORD, "memory/readings/moved.md")?;
    vault.delete("memory/readings/two.md", DeleteMode::Hard)?;

    assert!(vault.disk(RECORD).exists());
    assert!(vault.disk("memory/readings/two.md").exists());
    assert!(!vault.disk("memory/readings/moved.md").exists());
    Ok(())
}

#[test]
fn a_recursive_delete_the_store_refuses_removes_no_file() -> TestResult {
    let vault = seeded()?;
    vault.file("memory/readings/notes.txt", "n")?;
    vault.records.refuse_mutations();

    let deleted = vault.delete("memory/readings", DeleteMode::HardRecursive);

    assert_eq!(code(deleted), Some("records/database-busy"));
    assert!(vault.disk("memory/readings/notes.txt").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_recursive_delete_of_a_folder_that_cannot_be_emptied_keeps_the_records() -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    let vault = seeded()?;
    vault.file("memory/readings/locked/notes.txt", "n")?;
    let locked = vault.disk("memory/readings/locked");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500))?;

    let deleted = vault.delete("memory/readings", DeleteMode::HardRecursive);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700))?;

    assert_eq!(code(deleted), Some("io/delete"));
    assert_eq!(vault.records.paths(), [RECORD]);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn a_trashed_record_is_recoverable_from_the_platform_trash() -> TestResult {
    let vault = tempfile::tempdir()?;
    let data_home = tempfile::tempdir()?;

    let status = std::process::Command::new(std::env::current_exe()?)
        .args(["--exact", "trash_record_child"])
        .env("CONTEXTOS_RECORD_TRASH_VAULT", vault.path())
        .env("XDG_DATA_HOME", data_home.path())
        .status()?;

    assert!(status.success());
    let trashed = data_home.path().join("Trash/files/r-001.md");
    assert_eq!(std::fs::read_to_string(trashed)?, TEXT);
    assert!(data_home.path().join("Trash/info/r-001.md.trashinfo").is_file());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn trash_record_child() -> TestResult {
    let Some(directory) = std::env::var_os("CONTEXTOS_RECORD_TRASH_VAULT") else {
        return Ok(());
    };
    let vault = Vault::within(tempfile::tempdir_in(directory)?, Vec::new())?;
    vault.records.seed(RECORD, TEXT);

    let outcome = vault.delete(RECORD, DeleteMode::Trash)?;

    assert!(outcome.trashed);
    assert_eq!(vault.records.paths(), Vec::<String>::new());
    assert_eq!(
        std::fs::read_dir(vault.directory.path())?.count(),
        0,
        "no temporary folder is left"
    );
    Ok(())
}

/// Only here can the trash be moved to a folder of the test's own, and so blocked.
#[cfg(target_os = "linux")]
#[test]
fn a_record_that_cannot_be_trashed_is_not_deleted() -> TestResult {
    let data_home = tempfile::tempdir()?;
    // A file where the trash folder must go stops anything being trashed.
    std::fs::write(data_home.path().join("Trash"), "in the way")?;

    let status = std::process::Command::new(std::env::current_exe()?)
        .args(["--exact", "untrashable_record_child"])
        .env("CONTEXTOS_RECORD_UNTRASHABLE", "1")
        .env("XDG_DATA_HOME", data_home.path())
        .env("HOME", data_home.path())
        .status()?;

    assert!(status.success());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn untrashable_record_child() -> TestResult {
    if std::env::var_os("CONTEXTOS_RECORD_UNTRASHABLE").is_none() {
        return Ok(());
    }
    // Under the same folder as the home trash, so the trash used is the blocked one.
    let data_home = std::env::var_os("XDG_DATA_HOME").ok_or("no data home")?;
    let vault = Vault::within(tempfile::tempdir_in(data_home)?, Vec::new())?;
    vault.records.seed(RECORD, TEXT);

    let deleted = vault.delete(RECORD, DeleteMode::Trash);

    assert_eq!(code(deleted), Some("io/delete"));
    assert_eq!(vault.records.paths(), [RECORD]);
    Ok(())
}

#[test]
fn server_owned_folders_are_refused_before_the_store_is_asked() -> TestResult {
    let vault = seeded()?;
    let filesystem = vault
        .filesystem
        .clone()
        .with_server_owned_folders(vec![ServerOwnedFolder {
            folder: "memory".to_owned(),
            open: Vec::new(),
            code: "events/server-owned",
            remediation: "Leave it.",
        }]);
    let service = contextos_fs::FilesystemService::from(contextos_fs::FilesystemServiceConfig {
        filesystem,
        clock: record_support::FixedClock,
    });
    let before = vault.records.calls();

    let written = service.write_file(&contextos_core::WriteMutation {
        path: vault.path(RECORD)?,
        content: "x".to_owned().into(),
        expected_hash: None,
        force: true,
        origin: Origin::Tool("test".to_owned()),
    });

    assert_eq!(failure(written), Some("events/server-owned"));
    assert_eq!(vault.records.calls(), before);
    Ok(())
}

#[test]
fn a_vault_root_holding_only_records_is_not_empty() -> TestResult {
    let vault = seeded()?;

    let deleted = vault.delete(".", DeleteMode::Hard);

    assert_eq!(code(deleted), Some("io/directory-not-empty"));
    assert_eq!(vault.records.paths(), [RECORD]);
    Ok(())
}

#[test]
fn files_outside_every_store_are_changed_as_usual() -> TestResult {
    let vault = seeded()?;
    vault.file("loose/deep/note.md", "loose")?;

    let written = vault.write("plain.md", "plain", None)?;
    vault.rename("plain.md", "memory/plain.md")?;
    vault.rename("loose", "memory/loose")?;
    vault.delete("memory/loose", DeleteMode::HardRecursive)?;

    assert_eq!(written.content_hash, hash("plain"));
    assert_eq!(std::fs::read_to_string(vault.disk("memory/plain.md"))?, "plain");
    assert!(!vault.disk("memory/loose").exists());
    assert_eq!(vault.records.paths(), [RECORD]);
    Ok(())
}

#[test]
fn a_note_saved_since_it_was_looked_at_is_neither_overwritten_nor_removed() -> TestResult {
    let vault = Vault::new()?;
    let path = vault.path("notes/a.md")?;
    vault.file("notes/a.md", "saved just now")?;
    let looked_at = hash("generated");

    for refused in [
        vault.filesystem.write_note(&path, b"next", Some(&looked_at)),
        vault.filesystem.write_note(&path, b"next", None),
        vault.filesystem.remove_note(&path, &looked_at),
    ] {
        assert!(refused.is_err());
        assert_eq!(std::fs::read_to_string(vault.disk("notes/a.md"))?, "saved just now");
    }

    vault
        .filesystem
        .write_note(&path, b"next", Some(&hash("saved just now")))?;
    assert_eq!(std::fs::read_to_string(vault.disk("notes/a.md"))?, "next");
    vault.filesystem.remove_note(&path, &hash("next"))?;
    assert!(!vault.disk("notes/a.md").exists());
    vault.filesystem.remove_note(&path, &hash("next"))?;
    Ok(())
}

#[test]
fn a_file_and_the_companion_a_store_names_move_both_or_neither() -> TestResult {
    let vault = Vault::new()?;
    vault.file("memory/a.base", "base")?;
    vault.file("memory/a.md", "sidecar")?;
    vault.file("memory/taken.md", "other")?;
    let companion =
        |from: &str, to: &str| -> Result<_, Box<dyn std::error::Error>> { Ok((vault.path(from)?, vault.path(to)?)) };

    vault.records.pair(companion("memory/a.md", "memory/taken.md")?);
    let taken = vault.rename("memory/a.base", "memory/b.base");
    assert_eq!(code(taken), Some("io/destination-exists"));
    assert!(vault.disk("memory/a.base").is_file());

    // The first file has moved by the time the second cannot, and goes back.
    vault.records.pair(companion("memory/gone.md", "memory/b.md")?);
    let failed = vault.rename("memory/a.base", "memory/b.base");
    assert_eq!(code(failed), Some("io/filesystem"));
    assert!(vault.disk("memory/a.base").is_file());
    assert!(!vault.disk("memory/b.base").exists());

    vault.records.pair(companion("memory/a.md", "memory/b.md")?);
    let moved = vault.rename("memory/a.base", "memory/b.base")?;
    assert_eq!(moved.companion, Some(companion("memory/a.md", "memory/b.md")?));
    assert!(vault.disk("memory/b.base").is_file());
    assert!(vault.disk("memory/b.md").is_file());
    assert!(!vault.disk("memory/a.md").exists());
    Ok(())
}

#[test]
fn changing_and_describing_an_ordinary_file_never_lists_the_records() -> TestResult {
    let vault = seeded()?;
    vault.file("notes/held.md", "kept\n")?;

    vault.write("notes/plain.md", "text\n", None)?;
    vault.rename("notes/plain.md", "notes/moved.md")?;
    vault.delete("notes/moved.md", DeleteMode::Hard)?;
    vault.filesystem.file_info(&contextos_fs::FileInfoRequest {
        path: vault.path("notes/held.md")?,
    })?;

    assert_eq!(vault.records.lists(), 0);
    Ok(())
}
