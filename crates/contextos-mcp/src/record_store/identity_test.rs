//! A row whose contents cannot be told is taken to hold records, so nothing is removed on the strength of a failure.

use std::path::PathBuf;
use std::sync::Arc;

use contextos_core::{
    DeleteMode, DeleteMutation, DeleteOutcome, Origin, PipelineResult, RecordStore, RecordStoreError, RestoreMutation,
    WriteMutation, WriteOutcome, WritesVault,
};
use contextos_fs::FsError;
use contextos_records::{BaseId, NewBaseId};
use rusqlite::Connection;
use time::macros::datetime;

use super::super::folder::tests::{ONE, SIDECAR, Vault};
use crate::record_store::{VaultDirectories, VaultRecords, VaultRecordsConfig};
use crate::server::RoutedMutationService;

type BoxError = Box<dyn std::error::Error>;

/// A vault whose base of readings has had its one record deleted, with its `.base` file about to be deleted too.
fn emptied() -> Result<(Vault, DeleteMutation), BoxError> {
    let vault = Vault::holding(&[ONE])?;
    let delete = |relative: &str| -> Result<DeleteMutation, BoxError> {
        Ok(DeleteMutation {
            path: vault.path(relative)?,
            mode: DeleteMode::Trash,
            origin: Origin::Tool("test".to_owned()),
        })
    };
    vault.server.records.delete(&delete(ONE)?)?;
    let removal = delete("memory/reading.base")?;
    Ok((vault, removal))
}

fn code(answer: Result<(), RecordStoreError>) -> Option<String> {
    answer.err().map(|error| error.code().to_owned())
}

#[test]
fn a_base_whose_database_holds_no_records_may_be_deleted() -> Result<(), BoxError> {
    let (vault, removal) = emptied()?;

    assert_eq!(code(vault.server.records.check_delete(&removal)), None);
    Ok(())
}

#[test]
fn a_base_is_not_deleted_when_whether_it_holds_records_cannot_be_told() -> Result<(), BoxError> {
    let (vault, removal) = emptied()?;
    Connection::open(vault.database_file())?.execute_batch("DROP TABLE records_1")?;

    assert_eq!(
        code(vault.server.records.check_delete(&removal)).as_deref(),
        Some("records/base-holds-records")
    );
    Ok(())
}

#[test]
fn a_row_that_is_not_there_to_be_asked_about_is_taken_to_hold_records() -> Result<(), BoxError> {
    let (vault, removal) = emptied()?;
    let unregistered = BaseId::from(NewBaseId {
        base: "memory/none.base",
        at: datetime!(2026-12-30 10:00 +11),
    });
    let root = removal.path.root_id();

    assert!(vault.server.records.holds_records(root, &unregistered));
    // The server has the database open, and Windows removes no file that is.
    if cfg!(unix) {
        std::fs::remove_file(vault.database_file())?;
        assert!(vault.server.records.holds_records(root, &unregistered));
    }
    Ok(())
}

/// Saves the sidecar from outside just before each write reaches the pipeline, so that the change falls between the
/// server's read of the sidecar and its write, without depending on timing.
struct SavedMeanwhile {
    inner: Arc<RoutedMutationService>,
    sidecar: PathBuf,
    saved: String,
}

impl WritesVault for SavedMeanwhile {
    type Error = FsError;

    fn persist(&self, request: &WriteMutation) -> Result<PipelineResult<WriteOutcome>, FsError> {
        std::fs::write(&self.sidecar, &self.saved).map_err(|source| FsError::PersistTemporary {
            path: self.sidecar.clone(),
            source,
        })?;
        self.inner.persist(request)
    }

    fn restore(&self, request: &RestoreMutation) -> Result<PipelineResult<WriteOutcome>, FsError> {
        self.inner.restore(request)
    }

    fn delete(&self, request: &DeleteMutation) -> Result<PipelineResult<DeleteOutcome>, FsError> {
        self.inner.delete(request)
    }
}

#[test]
fn an_id_is_not_stamped_over_a_sidecar_saved_since_it_was_read() -> Result<(), BoxError> {
    let vault = Vault::holding(&[])?;
    let store = &vault.server.records;
    let records = VaultRecords::from(VaultRecordsConfig {
        roots: store.roots.clone(),
        files: store.files.clone(),
        directories: vec![VaultDirectories::default()],
        clock: store.clock.clone(),
    });
    let sidecar = vault.directory.path().join("memory/reading.md");
    let saved = format!("{SIDECAR}Saved meanwhile.\n");
    let writer = Arc::new(SavedMeanwhile {
        inner: Arc::clone(&vault.server.mutations),
        sidecar: sidecar.clone(),
        saved: saved.clone(),
    });
    records.write_through(&writer);
    let id = BaseId::from(NewBaseId {
        base: "memory/reading.base",
        at: datetime!(2026-12-30 10:00 +11),
    });
    let root = vault.path("memory/reading.base")?.root_id();

    let refused = records.stamp(root, "memory/reading.base", &id);

    assert_eq!(refused.err().map(|issue| issue.code()), Some("records/stamp-failed"));
    assert_eq!(std::fs::read_to_string(sidecar)?, saved);
    Ok(())
}
