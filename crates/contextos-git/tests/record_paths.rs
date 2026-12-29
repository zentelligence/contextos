//! Git over paths that a record store holds, where there may be no file at all.

use std::error::Error;
use std::path::Path;
use std::sync::{Arc, Mutex};

use contextos_core::{
    ContentHash, DeleteMutation, DeleteOutcome, MoveMutation, MoveOutcome, OpKind, OperationEvent, Origin,
    PipelineResult, RecordEntry, RecordScope, RecordStore, RecordStoreError, RecordText, RestoreMutation, VaultPath,
    VaultRoot, VaultRootId, VaultRootInput, VaultSet, VersionsVault, WriteMutation, WriteOutcome, WritesVault,
};
use contextos_git::{Git2Vault, Git2VaultConfig, GitRestoreRequest, GitWriteError};
use git2::Repository;
use tempfile::{TempDir, tempdir};
use time::macros::datetime;

mod support;

type TestResult = Result<(), Box<dyn Error>>;

fn hash_of_record() -> ContentHash {
    ContentHash::from([7; 32])
}

/// Holds one record at every path asked for, or cannot read at all.
#[derive(Debug)]
struct Store {
    readable: bool,
}

fn missing() -> RecordStoreError {
    RecordStoreError::Refused {
        code: "records/database-missing",
        message: "the record database is missing".to_owned(),
        remediation: "Restore the database from a backup.".into(),
    }
}

impl RecordStore for Store {
    fn scope(&self, _path: &VaultPath) -> Result<Option<RecordScope>, RecordStoreError> {
        Ok(None)
    }

    fn read(&self, path: &VaultPath) -> Result<Option<RecordText>, RecordStoreError> {
        if !self.readable {
            return Err(missing());
        }
        Ok(Some(RecordText {
            entry: RecordEntry {
                path: path.portable_relative(),
                size: 7,
                created: datetime!(2026-01-01 00:00 UTC),
                modified: datetime!(2026-01-01 00:00 UTC),
                revision: 1,
                content_hash: hash_of_record(),
            },
            content: "record\n".to_owned(),
        }))
    }

    fn list(&self, _root: VaultRootId) -> Result<Vec<RecordEntry>, RecordStoreError> {
        Ok(Vec::new())
    }

    fn write(&self, _request: &WriteMutation) -> Result<WriteOutcome, RecordStoreError> {
        Err(missing())
    }

    fn delete(&self, _request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError> {
        Err(missing())
    }

    fn move_record(&self, _request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError> {
        Err(missing())
    }

    fn delete_folder(&self, _request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError> {
        Err(missing())
    }

    fn move_folder(&self, _request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError> {
        Err(missing())
    }
}

/// Keeps what a restore asks to have written, and writes nothing.
#[derive(Default)]
struct Writer {
    restored: Mutex<Vec<(String, Option<ContentHash>)>>,
}

impl WritesVault for Writer {
    type Error = std::io::Error;

    fn persist(&self, _request: &WriteMutation) -> Result<PipelineResult<WriteOutcome>, Self::Error> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn restore(&self, request: &RestoreMutation) -> Result<PipelineResult<WriteOutcome>, Self::Error> {
        if let Ok(mut restored) = self.restored.lock() {
            restored.push((request.content.clone(), request.expected_hash.clone()));
        }
        Ok(PipelineResult {
            value: WriteOutcome {
                path: request.path.clone(),
                bytes_written: request.content.len(),
                content_hash: hash_of_record(),
                created: false,
            },
            event: None,
            warnings: Vec::new(),
        })
    }

    fn delete(&self, _request: &DeleteMutation) -> Result<PipelineResult<DeleteOutcome>, Self::Error> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// A repository whose one commit holds `note.md`, with the adapter over it.
fn repository() -> Result<(TempDir, VaultRoot, Git2Vault<support::FixedClock>), Box<dyn Error>> {
    let vault = tempdir()?;
    std::fs::write(vault.path().join("note.md"), "original\n")?;
    let root = VaultRoot::try_from(VaultRootInput {
        path: vault.path().to_path_buf(),
        managed: true,
        name: Some("vault".to_owned()),
    })?;
    let git = Git2Vault::try_from(Git2VaultConfig {
        root: root.clone(),
        roots: VaultSet::try_from(vec![root.clone()])?,
        clock: support::FixedClock,
        author_name: "Context OS MCP".to_owned(),
        author_email: "mcp@contextos.local".to_owned(),
        allow_destructive_restore: false,
        protected_restore_paths: Vec::new(),
    })?;
    git.initialise(&support::writer(&root)?)?;
    Ok((vault, root, git))
}

fn modified(root: &VaultRoot, path: &str) -> Result<OperationEvent, Box<dyn Error>> {
    Ok(OperationEvent {
        kind: OpKind::Modify,
        paths: vec![support::vault_path(root, path)?],
        origin: Origin::Tool("fs_write_file".to_owned()),
        summary: format!("Overwrote {path}"),
        at: datetime!(2026-07-18 18:30:00 +10:00),
    })
}

#[test]
fn a_path_with_no_file_that_was_never_tracked_leaves_nothing_to_commit() -> TestResult {
    let (vault, root, git) = repository()?;

    assert_eq!(git.stage(&modified(&root, "memory/reading/dune.md")?), Ok(()));

    assert_eq!(git.pending_commit_count()?, 0);
    assert_eq!(git.pending_generation()?, 0);
    assert_eq!(git.commit(None)?.commit_id, None);
    // Nor anything for a later process to recover.
    let pending = std::fs::read_dir(vault.path().join(".git/contextos-mcp/pending"));
    assert!(pending.map_or(true, |mut entries| entries.next().is_none()));
    Ok(())
}

#[test]
fn a_tracked_path_with_no_file_is_staged_as_removed() -> TestResult {
    let (vault, root, git) = repository()?;
    std::fs::remove_file(vault.path().join("note.md"))?;

    assert_eq!(git.stage(&modified(&root, "note.md")?), Ok(()));
    let committed = git.commit(None)?;

    assert_eq!(committed.committed_paths, [Path::new("note.md")]);
    let repository = Repository::open(vault.path())?;
    let tree = repository.head()?.peel_to_tree()?;
    assert!(tree.get_path(Path::new("note.md")).is_err());
    Ok(())
}

#[test]
fn a_restore_starts_from_the_record_and_not_from_the_file_at_its_path() -> TestResult {
    let (vault, root, git) = repository()?;
    std::fs::write(vault.path().join("note.md"), "edited since\n")?;
    let git = git.with_record_store(Arc::new(Store { readable: true }));
    let writer = Writer::default();

    let restored = git.restore(
        &GitRestoreRequest {
            path: support::vault_path(&root, "note.md")?,
            reference: "HEAD".to_owned(),
            dry_run: false,
        },
        &writer,
    )?;

    assert!(restored.diff.contains("-record"), "{}", restored.diff);
    assert!(!restored.diff.contains("edited since"), "{}", restored.diff);
    let written = writer
        .restored
        .lock()
        .map(|written| written.clone())
        .unwrap_or_default();
    assert_eq!(written, [("original\n".to_owned(), Some(hash_of_record()))]);
    Ok(())
}

#[test]
fn a_record_that_cannot_be_read_refuses_a_restore_under_the_stores_own_code() -> TestResult {
    let (_vault, root, git) = repository()?;
    let git = git.with_record_store(Arc::new(Store { readable: false }));

    let Err(error) = git.restore(
        &GitRestoreRequest {
            path: support::vault_path(&root, "note.md")?,
            reference: "HEAD".to_owned(),
            dry_run: true,
        },
        &Writer::default(),
    ) else {
        return Err("the restore was not refused".into());
    };

    assert_eq!(error.code(), "records/database-missing");
    let GitWriteError::Git(error) = error else {
        return Err("the refusal is the adapter's own".into());
    };
    assert_eq!(error.remediation(), Some("Restore the database from a backup."));
    Ok(())
}
