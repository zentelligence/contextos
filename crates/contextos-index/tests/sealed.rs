//! A folder sealed in the vault's set of roots is given no managed index and appears in none, since nothing can name a
//! path in it.

use contextos_core::{
    MaintainsIndexes, NoSubstrateServices, OpKind, OperationEvent, Origin, VaultPath, VaultPathInput, VaultRoot,
    VaultRootInput, VaultSet,
};
use contextos_fs::{
    Filesystem, FilesystemConfig, FilesystemService, FilesystemServiceConfig, FsLimits, default_hidden_patterns,
};
use contextos_index::{IndexService, IndexServiceConfig};
use tempfile::{TempDir, tempdir};
use time::OffsetDateTime;
use time::macros::datetime;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[derive(Clone, Copy, Debug)]
struct FixedClock;

impl contextos_core::Clock for FixedClock {
    fn now(&self) -> OffsetDateTime {
        datetime!(2026-07-18 18:30:00 +10:00)
    }
}

type Service = IndexService<Filesystem, FilesystemService<FixedClock>, FixedClock>;

/// A vault holding `state/note.md` and the sealed folder `state/records`, with its index service.
fn vault() -> Result<(TempDir, VaultSet, Service), Box<dyn std::error::Error>> {
    let vault = tempdir()?;
    std::fs::create_dir_all(vault.path().join("state/records"))?;
    std::fs::write(vault.path().join("state/records/held.sqlite"), "")?;
    std::fs::write(vault.path().join("state/note.md"), "# Note\n")?;
    let root = VaultRoot::try_from(VaultRootInput {
        path: vault.path().to_path_buf(),
        managed: true,
        name: Some("vault".to_owned()),
    })?;
    let roots = VaultSet::try_from(vec![root.clone()])?.sealing(&vault.path().join("state/records"))?;
    let filesystem = Filesystem::try_from(FilesystemConfig {
        roots: roots.clone(),
        limits: vec![FsLimits {
            max_read_bytes: 1024 * 1024,
            max_batch_files: 50,
        }],
        hidden: vec![default_hidden_patterns()],
        atomic_write_guard: None,
    })?;
    let writer = FilesystemService::from(FilesystemServiceConfig {
        filesystem: filesystem.clone(),
        clock: FixedClock,
    });
    let service = IndexService::try_from(IndexServiceConfig {
        root,
        roots: roots.clone(),
        reader: filesystem,
        writer,
        excluded: Vec::new(),
        clock: FixedClock,
        creation: contextos_core::NoCreationReports,
    })?;
    Ok((vault, roots, service))
}

fn path(roots: &VaultSet, raw: &str) -> Result<VaultPath, Box<dyn std::error::Error>> {
    Ok(VaultPath::try_from(VaultPathInput { roots, raw })?)
}

/// Asserts the index of `state` lists its note and not the sealed folder, which has no index.
fn assert_left_out(vault: &TempDir) -> TestResult {
    let index = std::fs::read_to_string(vault.path().join("state/index.md"))?;
    assert!(index.contains("note.md"), "{index}");
    assert!(!index.contains("records"), "{index}");
    assert!(!vault.path().join("state/records/index.md").exists());
    Ok(())
}

#[test]
fn a_rebuild_leaves_a_sealed_folder_out_and_counts_it_as_skipped() -> TestResult {
    let (vault, roots, service) = vault()?;

    let report = service.rebuild_report(
        &path(&roots, "state")?,
        Origin::Tool("vault_index_rebuild".to_owned()),
        false,
        &NoSubstrateServices,
    )?;

    assert_left_out(&vault)?;
    assert_eq!(report.skipped, 1);
    Ok(())
}

#[test]
fn maintaining_an_index_after_a_write_leaves_a_sealed_folder_out() -> TestResult {
    let (vault, roots, service) = vault()?;

    service
        .reconcile(&OperationEvent {
            kind: OpKind::Create,
            paths: vec![path(&roots, "state/note.md")?],
            origin: Origin::Tool("fs_write_file".to_owned()),
            summary: "Wrote a note".to_owned(),
            at: datetime!(2026-07-18 18:30:00 +10:00),
        })
        .map_err(|warning| warning.message)?;

    assert_left_out(&vault)
}
