//! The commands that run without a server build their own search, which must take in the records of a SQLite-primary
//! base: `contextos index` must not drop them, and `contextos doctor` must resolve links to them.

mod support;

use std::process::Command;

use contextos_search::{IndexesText, TantivyIndex, TextIndexConfig};
use serde_json::json;
use support::record_vault::{BoxError, RecordVault, ok};

const DUNE: &str = "memory/reading/dune.md";

#[test]
fn the_index_and_doctor_commands_take_in_records() -> Result<(), BoxError> {
    let vault = RecordVault::sqlite()?;
    vault.put("topics/plain.md", "---\ntitle: Plain\n---\n[[memory/reading/dune]]\n")?;
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let server = runtime.block_on(async { vault.server() })?;
    let content = "---\nid: dune\nstate: next\n---\n[[topics/plain]]\n";
    runtime.block_on(ok(&server, "fs_write_file", json!({"path": DUNE, "content": content})))?;
    drop(server);
    assert!(!vault.path(DUNE).exists(), "the record has no file");

    let settings = tempfile::tempdir()?;
    let config = settings.path().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "[[vault]]\npath = {:?}\nstate_directory = {:?}\nsqlite_directory = {:?}\n[vault.git]\nenabled = false\n",
            vault.vault.path(),
            vault.state.path(),
            vault.sqlite.path()
        ),
    )?;
    let config = config.to_str().ok_or("non-UTF-8 config")?;
    let run = |command: &str| -> Result<String, BoxError> {
        let output = Command::new(env!("CARGO_BIN_EXE_contextos"))
            .args(["--config", config, command])
            .env("HOME", settings.path())
            .env("USERPROFILE", settings.path())
            .output()?;
        Ok(String::from_utf8(output.stdout)?)
    };

    let indexed = run("index")?;
    let index = TantivyIndex::try_from(TextIndexConfig {
        directory: vault.state.path().join("index"),
        writer_lock_wait: TextIndexConfig::DEFAULT_WRITER_LOCK_WAIT,
    })?;
    assert!(index.entries()?.iter().any(|entry| entry.path == DUNE), "{indexed}");
    drop(index);

    let report = run("doctor")?;
    let links = report
        .lines()
        .find(|line| line.starts_with("Link integrity"))
        .ok_or_else(|| format!("no link check in {report}"))?;
    assert!(links.starts_with("Link integrity | PASS"), "{report}");
    assert!(links.contains("links checked"), "{report}");
    Ok(())
}
