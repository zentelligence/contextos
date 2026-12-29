//! Where the default folder of a vault's database falls inside a state directory, which may be deleted, the vault's
//! SQLite bases are refused and `doctor` says what to set. A process of its own, with a home of its own, asks.

mod support;

use std::process::Command;

use support::record_vault::{BoxError, RecordVault};

#[test]
fn a_default_database_folder_inside_the_state_directory_is_reported_and_never_made() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    let home = tempfile::tempdir()?;
    let settings = home.path().join("config.toml");
    // Every folder under `~/.contextos`, the default database folder among them, is then part of the state.
    std::fs::write(
        &settings,
        format!(
            "[[vault]]\npath = {:?}\nstate_directory = {:?}\n[vault.git]\nenabled = false\n",
            vault.vault.path(),
            home.path().join(".contextos")
        ),
    )?;

    let output = Command::new(env!("CARGO_BIN_EXE_contextos"))
        .arg("--config")
        .arg(&settings)
        .arg("doctor")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .output()?;

    let report = String::from_utf8(output.stdout)?;
    for part in [
        "records/sqlite-directory-in-state",
        "sqlite_directory",
        "memory/reading.base",
    ] {
        assert!(report.contains(part), "{part}: {report}");
    }
    assert!(!home.path().join(".contextos/sqlite").exists(), "{report}");
    Ok(())
}
