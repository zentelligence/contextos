use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use contextos_core::{
    ContentHash, DeleteMutation, DeleteOutcome, FolderQuery, FolderRecords, HeldRecord, MoveMutation, MoveOutcome,
    RecordContent, RecordEntry, RecordScope, RecordStore, RecordStoreError, RecordText, VaultPath, VaultRootId,
    WriteMutation, WriteOutcome,
};
use time::OffsetDateTime;

use crate::SearchFilesRequest;
use crate::read_fixture::Fixture;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A store holding `records` below `reading`, counting every question other than the one for a folder.
#[derive(Debug, Default)]
struct Holding {
    records: Vec<(&'static str, &'static str)>,
    refusing: bool,
    listed: AtomicUsize,
}

fn refusal() -> RecordStoreError {
    RecordStoreError::Refused {
        code: "records/database-missing",
        message: "gone".to_owned(),
        remediation: "restore it".into(),
    }
}

fn entry(path: &str, body: &str) -> RecordEntry {
    RecordEntry {
        path: path.to_owned(),
        size: u64::try_from(body.len()).unwrap_or_default(),
        created: OffsetDateTime::UNIX_EPOCH,
        modified: OffsetDateTime::UNIX_EPOCH,
        revision: 1,
        content_hash: ContentHash::from([7; 32]),
    }
}

impl RecordStore for Holding {
    fn scope(&self, _path: &VaultPath) -> Result<Option<RecordScope>, RecordStoreError> {
        Ok(None)
    }

    fn read(&self, _path: &VaultPath) -> Result<Option<RecordText>, RecordStoreError> {
        Ok(None)
    }

    fn entry(&self, _path: &VaultPath) -> Result<Option<RecordEntry>, RecordStoreError> {
        Ok(None)
    }

    fn read_folder(&self, query: &FolderQuery<'_>) -> Result<FolderRecords, RecordStoreError> {
        if self.refusing {
            return Err(refusal());
        }
        let folder = format!("{}/", query.folder.portable_relative());
        Ok(FolderRecords::Read {
            records: self
                .records
                .iter()
                .filter(|(path, _)| path.starts_with(&folder))
                .map(|(path, body)| HeldRecord {
                    entry: entry(path, body),
                    content: RecordContent::Fields {
                        fields: serde_json::Map::new(),
                        body: (*body).to_owned(),
                    },
                })
                .collect(),
            left_out: Vec::new(),
        })
    }

    fn list(&self, _root: VaultRootId) -> Result<Vec<RecordEntry>, RecordStoreError> {
        self.listed.fetch_add(1, Ordering::SeqCst);
        Ok(self.records.iter().map(|(path, body)| entry(path, body)).collect())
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

fn markdown_below(path: VaultPath) -> SearchFilesRequest {
    SearchFilesRequest {
        path,
        pattern: "**/*.md".to_owned(),
        exclude_patterns: Vec::new(),
        max_results: 100,
    }
}

#[test]
fn a_search_of_a_folder_hands_over_its_records_without_listing_them_first() -> TestResult {
    let fixture = Fixture::new()?;
    std::fs::create_dir(fixture.directory.path().join("reading"))?;
    fixture.write("reading/note.md", b"a file")?;
    let store = Arc::new(Holding {
        records: vec![("reading/dune.md", "sand"), ("reading/shelf/emma.md", "tea")],
        ..Holding::default()
    });
    let filesystem = fixture.filesystem.clone().with_record_store(Arc::clone(&store) as _);
    let request = markdown_below(fixture.write_path("reading")?);

    let mut found = filesystem.search_folder(&request)?;

    assert_eq!(
        found.paths,
        ["reading/dune.md", "reading/note.md", "reading/shelf/emma.md"].map(|path| path.trim_start_matches("reading/"))
    );
    assert_eq!(store.listed.load(Ordering::SeqCst), 0);
    assert!(found.notes.take("reading/dune.md").is_some());
    assert!(
        found.notes.take("reading/note.md").is_none(),
        "a file is read as the file it is"
    );
    Ok(())
}

#[test]
fn a_folder_the_store_refuses_is_never_searched_as_though_it_were_empty() -> TestResult {
    let fixture = Fixture::new()?;
    std::fs::create_dir(fixture.directory.path().join("reading"))?;
    let filesystem = fixture.filesystem.clone().with_record_store(Arc::new(Holding {
        refusing: true,
        ..Holding::default()
    }));

    let refused = filesystem.search_folder(&markdown_below(fixture.write_path("reading")?));

    assert_eq!(
        refused.err().map(|error| crate::FsErrorInfo::from(&error).code),
        Some("records/database-missing")
    );
    Ok(())
}

#[test]
fn a_record_that_a_single_read_would_not_read_is_not_handed_over() -> TestResult {
    let fixture = Fixture::new()?;
    std::fs::create_dir(fixture.directory.path().join("reading"))?;
    let oversized: &'static str = Box::leak("a".repeat(1024 * 1024 + 1).into_boxed_str());
    let filesystem = fixture.filesystem.clone().with_record_store(Arc::new(Holding {
        records: vec![
            ("reading/binary.md", "a\0b"),
            ("reading/large.md", oversized),
            ("reading/plain.md", "text"),
        ],
        ..Holding::default()
    }));

    let mut found = filesystem.search_folder(&markdown_below(fixture.write_path("reading")?))?;

    assert_eq!(found.paths, ["binary.md", "large.md", "plain.md"]);
    let taken = ["binary", "large", "plain"].map(|name| found.notes.take(&format!("reading/{name}.md")).is_some());
    assert_eq!(taken, [false, false, true]);
    Ok(())
}
