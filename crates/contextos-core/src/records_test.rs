use super::*;

use std::error::Error;

use time::OffsetDateTime;

use crate::{RecordForm, VaultPathInput, VaultRoot, VaultRootInput, VaultSet};

/// A store that can only list, so that every other answer is the port's own.
#[derive(Debug)]
struct Listing(&'static [&'static str]);

impl RecordStore for Listing {
    fn scope(&self, _path: &VaultPath) -> Result<Option<RecordScope>, RecordStoreError> {
        Ok(None)
    }

    fn read(&self, _path: &VaultPath) -> Result<Option<RecordText>, RecordStoreError> {
        Ok(None)
    }

    fn list(&self, _root: VaultRootId) -> Result<Vec<RecordEntry>, RecordStoreError> {
        Ok(self
            .0
            .iter()
            .map(|path| RecordEntry {
                path: (*path).to_owned(),
                size: 0,
                created: OffsetDateTime::UNIX_EPOCH,
                modified: OffsetDateTime::UNIX_EPOCH,
                revision: 1,
                content_hash: ContentHash::from([0; 32]),
            })
            .collect())
    }

    fn write(&self, request: &WriteMutation) -> Result<WriteOutcome, RecordStoreError> {
        Err(refused(&request.path))
    }

    fn delete(&self, request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError> {
        Err(refused(&request.path))
    }

    fn move_record(&self, request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError> {
        Err(refused(&request.source))
    }

    fn delete_folder(&self, request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError> {
        Err(refused(&request.path))
    }

    fn move_folder(&self, request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError> {
        Err(refused(&request.source))
    }
}

fn refused(path: &VaultPath) -> RecordStoreError {
    RecordStoreError::NotFound {
        path: path.portable_relative(),
    }
}

#[test]
fn a_store_that_can_only_list_tells_how_its_records_stand_to_a_path() -> Result<(), Box<dyn Error>> {
    let vault = tempfile::tempdir()?;
    let roots = VaultSet::try_from(vec![VaultRoot::try_from(VaultRootInput {
        path: vault.path().to_path_buf(),
        managed: true,
        name: Some("vault".to_owned()),
    })?])?;
    let store = Listing(&["memory/reading/dune.md", "memory/reading/shelf/emma.md"]);
    let standing = |raw: &str| -> Result<(bool, bool, bool), Box<dyn Error>> {
        let path = VaultPath::try_from(VaultPathInput { roots: &roots, raw })?;
        let found = store.standing(&path)?;
        Ok((found.at, found.below, found.above))
    };

    assert_eq!(standing("memory/reading/dune.md")?, (true, false, false));
    assert_eq!(standing("memory/reading")?, (false, true, false));
    assert_eq!(standing(".")?, (false, true, false));
    assert_eq!(standing("memory/reading/dune.md/part.md")?, (false, false, true));
    assert_eq!(standing("memory/read")?, (false, false, false));
    assert_eq!(standing("memory/Reading")?, (false, false, false));
    Ok(())
}

fn folder(includes_subfolders: bool) -> UnreadableRecords {
    UnreadableRecords::Folder {
        path: "memory/reading".to_owned(),
        includes_subfolders,
    }
}

#[test]
fn an_unreadable_folder_may_hold_the_notes_in_it_and_nothing_else() {
    let area = folder(false);
    assert!(area.may_hold("memory/reading/dune.md"));
    assert!(!area.may_hold("memory/reading/shelf/emma.md"));
    assert!(!area.may_hold("memory/readings/dune.md"));
    assert!(!area.may_hold("memory/reading.md"));
    assert!(!area.may_hold("memory/reading/index.md"));
    assert!(!area.may_hold("memory/reading/cover.png"));
}

#[test]
fn an_unreadable_folder_with_its_subfolders_may_hold_the_notes_below_it() {
    assert!(folder(true).may_hold("memory/reading/shelf/emma.md"));
}

#[test]
fn records_of_an_unknown_folder_may_be_any_note() {
    assert!(UnreadableRecords::Anywhere.may_hold("topics/plain.md"));
    assert!(!UnreadableRecords::Anywhere.may_hold("topics/index.md"));
    assert!(!UnreadableRecords::Anywhere.may_hold("memory/reading.base"));
}

#[test]
fn a_store_with_no_faster_way_leaves_each_path_of_a_folder_to_be_asked_about_by_itself() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let roots = VaultSet::try_from(vec![VaultRoot::try_from(VaultRootInput {
        path: directory.path().to_path_buf(),
        managed: true,
        name: Some("vault".to_owned()),
    })?])?;
    let folder = VaultPath::try_from(VaultPathInput {
        roots: &roots,
        raw: "memory",
    })?;

    let answer = Listing(&["memory/a.md"]).read_folder(&FolderQuery {
        folder: &folder,
        includes_subfolders: true,
        form: RecordForm::Fields,
    })?;

    assert_eq!(answer, FolderRecords::ReadSingly);
    Ok(())
}
