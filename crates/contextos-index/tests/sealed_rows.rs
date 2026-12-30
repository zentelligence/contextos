//! A managed index says nothing of what is sealed in its folder.

use contextos_core::{NoSubstrateServices, Origin, VaultPath, VaultPathInput, VaultRoot, VaultSet};
use contextos_fs::{
    Filesystem, FilesystemConfig, FilesystemService, FilesystemServiceConfig, FsLimits, default_hidden_patterns,
};
use contextos_index::{IndexService, IndexServiceConfig};
use time::OffsetDateTime;
use time::macros::datetime;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[derive(Clone, Copy, Debug)]
struct FixedClock;

impl contextos_core::Clock for FixedClock {
    fn now(&self) -> OffsetDateTime {
        datetime!(2026-12-30 18:30:00 +11:00)
    }
}

#[test]
fn a_database_kept_in_a_folder_of_the_vault_is_left_out_of_that_folders_index() -> TestResult {
    let vault = tempfile::Builder::new().prefix("vault").tempdir()?;
    std::fs::create_dir(vault.path().join("data"))?;
    for name in ["records.sqlite.md", "Records.SQLite-notes.md", "kept.md"] {
        std::fs::write(vault.path().join("data").join(name), "text\n")?;
    }
    let root = VaultRoot::try_from(vault.path().to_path_buf())?;
    let roots = VaultSet::try_from(vec![root.clone()])?.sealing_names(&vault.path().join("data"), "records.sqlite")?;
    let filesystem = Filesystem::try_from(FilesystemConfig {
        roots: roots.clone(),
        limits: vec![FsLimits {
            max_read_bytes: 1024 * 1024,
            max_batch_files: 50,
        }],
        hidden: vec![default_hidden_patterns()],
        atomic_write_guard: None,
    })?;
    let service = IndexService::try_from(IndexServiceConfig {
        root,
        roots: roots.clone(),
        reader: filesystem.clone(),
        writer: FilesystemService::from(FilesystemServiceConfig {
            filesystem,
            clock: FixedClock,
        }),
        excluded: Vec::new(),
        clock: FixedClock,
        creation: contextos_core::NoCreationReports,
    })?;
    let directory = VaultPath::try_from(VaultPathInput {
        roots: &roots,
        raw: "data",
    })?;

    service.rebuild(&directory, Origin::Tool("test".to_owned()), &NoSubstrateServices)?;

    let index = std::fs::read_to_string(vault.path().join("data/index.md"))?;
    assert!(index.contains("data/kept.md"), "{index}");
    assert!(!index.to_lowercase().contains("records.sqlite"), "{index}");
    Ok(())
}
