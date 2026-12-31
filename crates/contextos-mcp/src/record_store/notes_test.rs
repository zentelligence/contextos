//! The order in which a base's notes are brought into line with its records.

use std::collections::BTreeSet;

use contextos_core::{DeleteMode, DeleteMutation, Origin, RecordStore};

use super::super::folder::tests::{SIDECAR, Vault};
use super::{NotesOutcome, Touched};
use crate::record_store::catalogue::Concern;
use crate::record_store::declaration::Declaration;

type BoxError = Box<dyn std::error::Error>;

const BASE: &str = "memory/reading.base";
const LATER: &str = "memory/reading/b.md";
const EARLIER: &str = "memory/reading/a.md";

/// Where two names differ only in case, a file system that ignores case takes them for one file, so the note left
/// behind has to be gone before the new one is written. The order is asked for here with names that differ in more, so
/// that it shows on any file system: the path written sorts before the path removed.
#[test]
fn every_note_left_behind_is_removed_before_any_note_is_written() -> Result<(), BoxError> {
    let vault = Vault::holding(&[])?;
    std::fs::write(
        vault.directory.path().join("memory/reading.md"),
        SIDECAR.replace("secondary: none", "secondary: notes"),
    )?;
    let store = vault.server.records.as_ref();
    let root = vault.path(BASE)?.root_id();
    let touched = || -> Result<Touched, BoxError> {
        let (_, mut catalogue) = store.catalogue(root)?;
        catalogue.watch(BASE);
        drop(catalogue);
        let (_, catalogue) = store.refreshed(root, Concern::Every)?;
        let Some(Declaration::Sqlite(base)) = catalogue.declared(BASE).map(|declared| declared.declaration.clone())
        else {
            return Err("the reading base keeps its records in SQLite".into());
        };
        Ok(Touched {
            root,
            base,
            named: BTreeSet::new(),
        })
    };
    vault.write(LATER)?;
    store.reconcile(&touched()?, &mut NotesOutcome::default());
    assert!(vault.directory.path().join(LATER).is_file());
    store.delete(&DeleteMutation {
        path: vault.path(LATER)?,
        mode: DeleteMode::Trash,
        origin: Origin::Tool("test".to_owned()),
    })?;
    vault.write(EARLIER)?;

    let mut outcome = NotesOutcome::default();
    store.reconcile(&touched()?, &mut outcome);

    assert_eq!(outcome.changed, [vault.path(LATER)?, vault.path(EARLIER)?]);
    Ok(())
}
