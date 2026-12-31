//! A recursive delete, which only the server's own callers can ask for, is held to the same rules as a single one.

use contextos_core::{
    DeleteMode, DeleteMutation, LocalClock, LocalClockInput, OperatorTimeZone, Origin, RecordStoreError, VaultPath,
    VaultPathInput, VaultRoot, VaultSet,
};
use contextos_fs::{Filesystem, FilesystemConfig, FsLimits, default_hidden_patterns};
use contextos_records::{BaseId, BaseLocation, BaseRole, NewBase, NewBaseId, Record, RecordColumns, VaultDatabase};
use serde_json::json;
use time::macros::datetime;

use crate::record_store::{VaultDirectories, VaultRecords, VaultRecordsConfig};
use crate::server_clock::ServerClock;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A vault whose folder `library` holds the sidecar of a registered base of records, with or without its `.base`
/// file.
struct Library {
    _directories: [tempfile::TempDir; 3],
    records: VaultRecords,
    database: VaultDatabase,
    id: BaseId,
    columns: RecordColumns,
    removal: DeleteMutation,
}

impl Library {
    fn new(base_file: bool) -> Result<Self, Box<dyn std::error::Error>> {
        let vault = tempfile::Builder::new().prefix("vault").tempdir()?;
        let state = tempfile::tempdir()?;
        let sqlite = tempfile::tempdir()?;
        let at = datetime!(2026-12-29 10:00 +11);
        let id = BaseId::from(NewBaseId {
            base: "library/a.base",
            at,
        });
        std::fs::create_dir(vault.path().join("library"))?;
        if base_file {
            std::fs::write(
                vault.path().join("library/a.base"),
                "filters: file.inFolder(\"held\")\n",
            )?;
        }
        std::fs::write(
            vault.path().join("library/a.md"),
            format!("---\nprimary: sqlite\nbase_id: '{}'\n---\n", id.as_ref()),
        )?;
        let columns = json!({"columns": {"state": {"type": "text"}}});
        let columns = RecordColumns::try_from(columns.as_object().ok_or("an object")?)?;
        let mut database = VaultDatabase::open_or_create(sqlite.path())?;
        database.register(NewBase {
            id: &id,
            location: &BaseLocation {
                path: "library/a.base".to_owned(),
                folder: "held".to_owned(),
                includes_subfolders: true,
            },
            role: BaseRole::Primary,
            columns: &columns,
        })?;
        let roots = VaultSet::try_from(vec![VaultRoot::try_from(vault.path().to_path_buf())?])?;
        let files = Filesystem::try_from(FilesystemConfig {
            roots: roots.clone(),
            limits: vec![FsLimits {
                max_read_bytes: 1024 * 1024,
                max_batch_files: 50,
            }],
            hidden: vec![default_hidden_patterns()],
            atomic_write_guard: None,
        })?;
        let records = VaultRecords::from(VaultRecordsConfig {
            roots: roots.clone(),
            files,
            directories: vec![VaultDirectories {
                state: state.path().to_path_buf(),
                sqlite: Some(sqlite.path().to_path_buf()),
            }],
            clock: LocalClock::from(LocalClockInput {
                clock: ServerClock::from(move || at),
                zone: OperatorTimeZone::try_from(&crate::config::ServerConfig::default())?,
            }),
        });
        let removal = DeleteMutation {
            path: VaultPath::try_from(VaultPathInput {
                roots: &roots,
                raw: "library",
            })?,
            mode: DeleteMode::HardRecursive,
            origin: Origin::Internal("test".to_owned()),
        };
        Ok(Self {
            _directories: [vault, state, sqlite],
            records,
            database,
            id,
            columns,
            removal,
        })
    }

    /// Gives the base one record.
    fn fill(&mut self) -> TestResult {
        self.database.records_of(&self.id, &self.columns)?.insert(
            &Record {
                path: "held/one.md".to_owned(),
                frontmatter: json!({"id": "one"}).as_object().cloned().ok_or("an object")?,
                body: String::new(),
                content_hash: contextos_core::ContentHash::from([0; 32]),
                size: 0,
            },
            datetime!(2026-12-29 10:00 +11),
        )?;
        Ok(())
    }

    /// The code the recursive delete is refused with, if it is.
    fn refusal(&self) -> Option<&'static str> {
        match self.records.check_removal(&self.removal) {
            Err(RecordStoreError::Refused { code, .. }) => Some(code),
            _ => None,
        }
    }
}

#[test]
fn a_folder_holding_a_base_that_holds_records_is_not_deleted_recursively() -> TestResult {
    let mut library = Library::new(true)?;
    assert_eq!(
        library.records.check_removal(&library.removal),
        Ok(()),
        "an empty database keeps nothing"
    );

    library.fill()?;

    assert_eq!(library.refusal(), Some("records/base-holds-records"));
    Ok(())
}

#[test]
fn a_folder_holding_a_stranded_sidecar_of_records_is_not_deleted_recursively() -> TestResult {
    let mut library = Library::new(false)?;
    assert_eq!(library.records.check_removal(&library.removal), Ok(()));

    library.fill()?;

    assert_eq!(library.refusal(), Some("records/sidecar-delete-unsupported"));
    Ok(())
}
