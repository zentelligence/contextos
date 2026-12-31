//! What a base is judged to be when what its row holds cannot be told.

use std::sync::{Arc, Mutex, PoisonError};

use contextos_core::{DeleteMode, DeleteMutation, Origin, RecordStore};
use rusqlite::Connection;

use super::super::folder::tests::{ONE, SIDECAR, Vault};
use crate::record_store::catalogue::Concern;

type BoxError = Box<dyn std::error::Error>;

const FOLDER: &str = "memory/reading";

/// A vault whose base of readings has given up its records: the last is deleted and the sidecar says notes, so the row
/// left in the register, holding nothing, says nothing against it.
fn vault_given_up() -> Result<Vault, BoxError> {
    let vault = Vault::holding(&[ONE])?;
    vault.server.records.delete(&DeleteMutation {
        path: vault.path(ONE)?,
        mode: DeleteMode::Trash,
        origin: Origin::Tool("test".to_owned()),
    })?;
    let notes = SIDECAR.replace("primary: sqlite\nsecondary: none\n", "");
    std::fs::write(vault.directory.path().join("memory/reading.md"), notes)?;
    Ok(vault)
}

/// The code the folder of readings is refused with, if it is.
fn refusal(vault: &Vault) -> Result<Option<String>, BoxError> {
    let answer = vault.server.records.check_folder(&vault.path(FOLDER)?);
    Ok(answer.err().map(|error| error.code().to_owned()))
}

#[test]
fn a_row_holding_nothing_leaves_a_base_of_notes_as_it_is() -> Result<(), BoxError> {
    assert_eq!(refusal(&vault_given_up()?)?, None);
    Ok(())
}

#[test]
fn a_base_is_refused_when_whether_its_row_holds_records_cannot_be_told() -> Result<(), BoxError> {
    let vault = vault_given_up()?;
    Connection::open(vault.database_file())?.execute_batch("DROP TABLE records_1")?;

    assert_eq!(refusal(&vault)?.as_deref(), Some("records/primary-changed"));
    Ok(())
}

/// The lock falls after the register has been read and before what the row holds is asked. This takes the one wait the
/// server makes for a locked database.
#[test]
fn a_refusal_made_while_the_database_was_locked_for_a_moment_does_not_outlast_the_lock() -> Result<(), BoxError> {
    let vault = vault_given_up()?;
    assert_eq!(refusal(&vault)?, None);
    let holder = Arc::new(Mutex::new(Connection::open(vault.database_file())?));
    let locking = Arc::clone(&holder);
    let root = vault.path(FOLDER)?.root_id();
    vault.server.records.catalogue(root)?.1.before_judging.0 = Some(Box::new(move || {
        let holder = locking.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(error) = holder.execute_batch("BEGIN EXCLUSIVE") {
            tracing::error!(%error, "the test could not take its lock");
        }
    }));

    assert_eq!(refusal(&vault)?.as_deref(), Some("records/primary-changed"));
    holder
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .execute_batch("COMMIT")?;

    assert_eq!(refusal(&vault)?, None);
    Ok(())
}

/// A base renamed by hand is looked for as soon as its registered file is seen to have gone, even by a question that
/// concerns neither name.
#[test]
fn a_registered_base_that_has_gone_is_searched_for_by_any_question() -> Result<(), BoxError> {
    let vault = Vault::holding(&[ONE])?;
    let root = vault.path(FOLDER)?.root_id();
    let elsewhere = Concern::Path("notes/other.md");
    drop(vault.server.records.judged(root, elsewhere)?);
    for extension in ["base", "md"] {
        std::fs::rename(
            vault.directory.path().join(format!("memory/reading.{extension}")),
            vault.directory.path().join(format!("memory/books.{extension}")),
        )?;
    }

    let (_, catalogue) = vault.server.records.judged(root, elsewhere)?;

    assert!(catalogue.declared("memory/books.base").is_some());
    Ok(())
}
