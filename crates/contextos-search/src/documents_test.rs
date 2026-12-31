use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use contextos_core::{
    ContentHash, DeleteMutation, DeleteOutcome, FolderQuery, FolderRecords, HeldRecord, MoveMutation, MoveOutcome,
    RecordContent, RecordEntry, RecordScope, RecordStore, RecordStoreError, RecordText, VaultPath, VaultRoot,
    VaultRootId, VaultRootInput, VaultSet, WriteMutation, WriteOutcome,
};
use time::OffsetDateTime;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Records whose text is their path, counting how often one is asked for by itself and how often a folder is.
#[derive(Debug)]
struct Counting {
    paths: Vec<String>,
    singly: AtomicUsize,
    folders: AtomicUsize,
    refusing_folders: bool,
}

fn refusal() -> RecordStoreError {
    RecordStoreError::Refused {
        code: "records/unexpected",
        message: "not asked in this test".to_owned(),
        remediation: "none".into(),
    }
}

fn entry(path: &str) -> RecordEntry {
    RecordEntry {
        path: path.to_owned(),
        size: 1,
        created: OffsetDateTime::UNIX_EPOCH,
        modified: OffsetDateTime::UNIX_EPOCH,
        revision: 1,
        content_hash: ContentHash::from([7; 32]),
    }
}

impl RecordStore for Counting {
    fn scope(&self, _path: &VaultPath) -> Result<Option<RecordScope>, RecordStoreError> {
        Ok(None)
    }

    fn read(&self, path: &VaultPath) -> Result<Option<RecordText>, RecordStoreError> {
        self.singly.fetch_add(1, Ordering::SeqCst);
        let path = path.portable_relative();
        Ok(Some(RecordText {
            entry: entry(&path),
            content: path,
        }))
    }

    fn read_folder(&self, query: &FolderQuery<'_>) -> Result<FolderRecords, RecordStoreError> {
        self.folders.fetch_add(1, Ordering::SeqCst);
        if self.refusing_folders {
            return Err(refusal());
        }
        let folder = query.folder.portable_relative();
        Ok(FolderRecords::Read {
            records: self
                .paths
                .iter()
                .filter(|path| path.rsplit_once('/').is_some_and(|(parent, _)| parent == folder))
                .map(|path| HeldRecord {
                    entry: entry(path),
                    content: RecordContent::Text(path.clone()),
                })
                .collect(),
            left_out: Vec::new(),
        })
    }

    fn list(&self, _root: VaultRootId) -> Result<Vec<RecordEntry>, RecordStoreError> {
        Ok(self.paths.iter().map(|path| entry(path)).collect())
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
}

/// The documents of a vault holding `count` records in each of two folders.
fn documents(
    count: usize,
    refusing_folders: bool,
) -> Result<(tempfile::TempDir, Arc<Counting>, Documents), Box<dyn std::error::Error>> {
    let vault = tempfile::tempdir()?;
    let roots = VaultSet::try_from(vec![VaultRoot::try_from(VaultRootInput {
        path: vault.path().to_path_buf(),
        managed: true,
        name: Some("vault".to_owned()),
    })?])?;
    let store = Arc::new(Counting {
        paths: ["a", "b"]
            .iter()
            .flat_map(|folder| (0..count).map(move |number| format!("{folder}/{number:02}.md")))
            .collect(),
        singly: AtomicUsize::new(0),
        folders: AtomicUsize::new(0),
        refusing_folders,
    });
    let root_id = roots
        .iter()
        .position(|_| true)
        .map(VaultRootId::try_from)
        .ok_or("no root")??;
    let source = RecordSource {
        store: Arc::clone(&store) as _,
        roots,
    };
    let documents = Documents::with_records(vault.path().to_path_buf(), source, root_id);
    Ok((vault, store, documents))
}

fn asked(store: &Counting) -> (usize, usize) {
    (
        store.singly.load(Ordering::SeqCst),
        store.folders.load(Ordering::SeqCst),
    )
}

#[test]
fn a_pass_over_folders_of_records_asks_for_each_folder_once_however_many_it_holds() -> TestResult {
    let (_vault, store, documents) = documents(20, false)?;
    let snapshot = documents.snapshot();

    for path in documents.markdown(&snapshot, &[])? {
        let text = documents.read_listed(&snapshot, &path)?.ok_or("no record")?;
        assert_eq!(text.content, path);
    }

    // The first record of each folder is read alone: a single changed note costs no more than itself.
    assert_eq!(asked(&store), (2, 2));
    Ok(())
}

#[test]
fn records_of_a_folder_that_cannot_be_read_together_are_each_asked_for_by_themselves() -> TestResult {
    let (_vault, store, documents) = documents(3, true)?;
    let snapshot = documents.snapshot();

    for path in documents.markdown(&snapshot, &[])? {
        assert!(documents.read_listed(&snapshot, &path)?.is_some(), "{path}");
    }

    assert_eq!(asked(&store), (6, 2));
    Ok(())
}
