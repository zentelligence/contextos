//! A move that a record store cannot take in once the files have gone: the files go back, records that went with them
//! go back too, and what could not be put back is what the failure names.

mod record_support;

use std::path::PathBuf;

use record_support::{RefusedMove, TestResult, Vault, code};

const RECORD: &str = "memory/readings/2026/r-001.md";
const MOVED_RECORD: &str = "memory/readings/2027/r-001.md";

/// A folder holding no records, to be moved.
fn files() -> Result<Vault, Box<dyn std::error::Error>> {
    let vault = Vault::new()?;
    vault.file("bases/a.txt", "a")?;
    Ok(vault)
}

/// A folder of records, to be moved.
fn records() -> Result<Vault, Box<dyn std::error::Error>> {
    let vault = Vault::new()?;
    vault.records.seed(RECORD, "state: next\n");
    vault.file("memory/readings/2026/scan.pdf", "scan")?;
    Ok(vault)
}

fn there_and_back(from: &str, to: &str) -> Vec<(String, String)> {
    vec![(from.to_owned(), to.to_owned()), (to.to_owned(), from.to_owned())]
}

#[test]
fn a_move_of_files_alone_that_is_not_taken_in_is_put_back_without_touching_records() -> TestResult {
    let vault = files()?;
    vault.records.refuse_moved(RefusedMove::RecordsStuck);

    let result = vault.rename("bases", "config/bases");

    assert_eq!(code(result), Some("records/database-busy"));
    assert!(vault.disk("bases/a.txt").is_file());
    assert!(!vault.disk("config/bases").exists());
    assert_eq!(vault.records.moves_told(), there_and_back("bases", "config/bases"));
    Ok(())
}

#[test]
fn a_record_moved_alone_goes_back_when_the_move_is_not_taken_in() -> TestResult {
    let vault = records()?;
    vault.records.refuse_moved(RefusedMove::Only);

    let result = vault.rename(RECORD, MOVED_RECORD);

    assert_eq!(code(result), Some("records/database-busy"));
    assert_eq!(vault.records.paths(), [RECORD]);
    Ok(())
}

#[test]
fn records_moved_with_their_folder_go_back_when_the_move_is_not_taken_in() -> TestResult {
    let vault = records()?;
    vault.records.refuse_moved(RefusedMove::Only);

    let result = vault.rename("memory/readings/2026", "memory/readings/2027");

    assert_eq!(code(result), Some("records/database-busy"));
    assert_eq!(vault.records.paths(), [RECORD]);
    assert!(vault.disk("memory/readings/2026/scan.pdf").is_file());
    Ok(())
}

#[test]
fn records_that_cannot_go_back_are_named_apart_from_the_files_that_did() -> TestResult {
    let vault = records()?;
    vault.records.refuse_moved(RefusedMove::RecordsStuck);

    let error = vault
        .rename("memory/readings/2026", "memory/readings/2027")
        .err()
        .ok_or("the move was not refused")?;

    let message = error.to_string();
    assert!(message.contains("the files are back"), "{message}");
    assert!(message.contains("records"), "{message}");
    assert!(!message.contains("its files are now at"), "{message}");
    assert_eq!(code::<()>(Err(error)), Some("fs/left-moved"));
    assert!(vault.disk("memory/readings/2026/scan.pdf").is_file());
    assert_eq!(
        vault.records.moves_told(),
        there_and_back("memory/readings/2026", "memory/readings/2027")
    );
    Ok(())
}

#[test]
fn files_that_cannot_go_back_are_named_where_they_are() -> TestResult {
    let vault = files()?;
    vault.records.refuse_moved(RefusedMove::Occupied(vault.disk("bases")));

    let error = vault
        .rename("bases", "config/bases")
        .err()
        .ok_or("the move was not refused")?;

    let message = error.to_string();
    let now: PathBuf = vault.disk("config/bases").components().collect();
    assert!(message.contains("its files are now at"), "{message}");
    assert!(message.contains(&now.display().to_string()), "{message}");
    assert_eq!(code::<()>(Err(error)), Some("fs/left-moved"));
    assert!(vault.disk("config/bases/a.txt").is_file());
    Ok(())
}
