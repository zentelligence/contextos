//! A managed index of a folder of records lists it and takes each row's title and summary from one question of the
//! store.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use contextos_core::{
    ContentHash, DeleteMutation, DeleteOutcome, FolderContents, FolderQuery, FolderRecords, HeldRecord, MoveMutation,
    MoveOutcome, NoSubstrateServices, Origin, RecordContent, RecordEntry, RecordScope, RecordStanding, RecordStore,
    RecordStoreError, RecordText, VaultPath, VaultPathInput, VaultRoot, VaultRootId, VaultRootInput, VaultSet,
    WriteMutation, WriteOutcome,
};
use contextos_fs::{
    Filesystem, FilesystemConfig, FilesystemService, FilesystemServiceConfig, FsLimits, default_hidden_patterns,
};
use contextos_index::{IndexService, IndexServiceConfig};
use serde_json::{Value, json};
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

/// One record at `reading/dune.md`, which can only be read with its folder's listing.
#[derive(Debug, Default)]
struct OneRecord {
    /// How often a folder's listing, a folder's records, and every record were asked for.
    listings: AtomicUsize,
    folders: AtomicUsize,
    everything: AtomicUsize,
}

fn refusal() -> RecordStoreError {
    RecordStoreError::Refused {
        code: "records/unexpected",
        message: "not asked in this test".to_owned(),
        remediation: "none".into(),
    }
}

fn entry() -> RecordEntry {
    RecordEntry {
        path: "reading/dune.md".to_owned(),
        size: 10,
        created: OffsetDateTime::UNIX_EPOCH,
        modified: OffsetDateTime::UNIX_EPOCH,
        revision: 1,
        content_hash: ContentHash::from([7; 32]),
    }
}

impl RecordStore for OneRecord {
    fn scope(&self, _path: &VaultPath) -> Result<Option<RecordScope>, RecordStoreError> {
        Ok(None)
    }

    fn read(&self, _path: &VaultPath) -> Result<Option<RecordText>, RecordStoreError> {
        Ok(None)
    }

    fn read_folder(&self, _query: &FolderQuery<'_>) -> Result<FolderRecords, RecordStoreError> {
        self.folders.fetch_add(1, Ordering::SeqCst);
        Err(refusal())
    }

    fn list_folder(&self, folder: &VaultPath) -> Result<Option<FolderContents>, RecordStoreError> {
        self.listings.fetch_add(1, Ordering::SeqCst);
        let Value::Object(fields) = json!({"title": "Sand and spice", "summary": "A desert planet."}) else {
            return Err(refusal());
        };
        let records = if folder.portable_relative() == "reading" {
            vec![HeldRecord {
                entry: entry(),
                content: RecordContent::Fields {
                    fields,
                    body: String::new(),
                },
            }]
        } else {
            Vec::new()
        };
        Ok(Some(FolderContents {
            records,
            ..FolderContents::default()
        }))
    }

    /// Said without listing, as a store with an index over its paths says it, so that a missing file asks for none.
    fn standing(&self, _path: &VaultPath) -> Result<RecordStanding, RecordStoreError> {
        Ok(RecordStanding::default())
    }

    fn list(&self, _root: VaultRootId) -> Result<Vec<RecordEntry>, RecordStoreError> {
        self.everything.fetch_add(1, Ordering::SeqCst);
        Ok(vec![entry()])
    }

    fn write(&self, _request: &WriteMutation) -> Result<WriteOutcome, RecordStoreError> {
        Err(refusal())
    }

    fn delete(&self, _request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError> {
        Err(refusal())
    }

    fn move_record(&self, _request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError> {
        Err(refusal())
    }

    fn delete_folder(&self, _request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError> {
        Err(refusal())
    }

    fn move_folder(&self, _request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError> {
        Err(refusal())
    }

    fn check_write(&self, _request: &WriteMutation) -> Result<(), RecordStoreError> {
        Ok(())
    }
}

/// The managed index of the folder `reading`, rebuilt through `store`.
fn rebuilt(store: Arc<OneRecord>) -> Result<String, Box<dyn std::error::Error>> {
    let vault = tempfile::tempdir()?;
    std::fs::create_dir(vault.path().join("reading"))?;
    let root = VaultRoot::try_from(VaultRootInput {
        path: vault.path().to_path_buf(),
        managed: true,
        name: Some("vault".to_owned()),
    })?;
    let roots = VaultSet::try_from(vec![root.clone()])?;
    let filesystem = Filesystem::try_from(FilesystemConfig {
        roots: roots.clone(),
        limits: vec![FsLimits {
            max_read_bytes: 1024 * 1024,
            max_batch_files: 50,
        }],
        hidden: vec![default_hidden_patterns()],
        atomic_write_guard: None,
    })?;
    // The index itself is a file, so it is written past the store.
    let writer = FilesystemService::from(FilesystemServiceConfig {
        filesystem: filesystem.clone(),
        clock: FixedClock,
    });
    let service = IndexService::try_from(IndexServiceConfig {
        root,
        roots: roots.clone(),
        reader: filesystem.with_record_store(store),
        writer,
        excluded: Vec::new(),
        clock: FixedClock,
        creation: contextos_core::NoCreationReports,
    })?;
    let directory = VaultPath::try_from(VaultPathInput {
        roots: &roots,
        raw: "reading",
    })?;

    service.rebuild(
        &directory,
        Origin::Tool("vault_index_rebuild".to_owned()),
        &NoSubstrateServices,
    )?;

    Ok(std::fs::read_to_string(vault.path().join("reading/index.md"))?)
}

#[test]
fn a_row_for_a_record_takes_its_title_and_summary_from_the_record_read_with_its_folder() -> TestResult {
    let index = rebuilt(Arc::new(OneRecord::default()))?;

    assert!(
        index.contains("| [[reading/dune.md|Sand and spice]] | A desert planet. <!-- auto --> |"),
        "{index}"
    );
    Ok(())
}

#[test]
fn a_folder_is_listed_and_its_records_read_by_one_question() -> TestResult {
    let store = Arc::new(OneRecord::default());

    rebuilt(Arc::clone(&store))?;

    let asked = [&store.listings, &store.folders, &store.everything].map(|count| count.load(Ordering::SeqCst));
    assert_eq!(asked, [1, 0, 0]);
    Ok(())
}
