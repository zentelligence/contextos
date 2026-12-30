//! A row whose contents cannot be told is taken to hold records, so nothing is removed on the strength of a failure.

use contextos_core::{DeleteMode, DeleteMutation, Origin, RecordStore, RecordStoreError};
use contextos_records::{BaseId, NewBaseId};
use rusqlite::Connection;
use time::macros::datetime;

use super::super::folder::tests::{ONE, Vault};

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
    std::fs::remove_file(vault.database_file())?;
    assert!(vault.server.records.holds_records(root, &unregistered));
    Ok(())
}
