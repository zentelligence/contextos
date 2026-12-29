//! Refusals no tool call can reach: the tools neither delete a folder with its files nor write bytes as a record, but
//! other callers of the store may.

use contextos_core::{
    DeleteMode, DeleteMutation, Origin, RecordStore, RecordStoreError, VaultPath, VaultPathInput, WriteContent,
    WriteMutation,
};

use super::VaultRecords;
use crate::{Config, ContextOsServer};

type BoxError = Box<dyn std::error::Error>;

const TEMPLATE: &str = "---\ntype: book\ncolumns:\n  state: {type: text}\n---\n";

/// Two bases, `reading` and `films`, each with one record and no notes, defined outside their records folders.
fn two_bases() -> Result<(tempfile::TempDir, tempfile::TempDir, ContextOsServer), BoxError> {
    let vault = tempfile::Builder::new().prefix("vault").tempdir()?;
    let state = tempfile::tempdir()?;
    for folder in ["templates", "bases", "data"] {
        std::fs::create_dir(vault.path().join(folder))?;
    }
    std::fs::write(vault.path().join("templates/reading.md"), TEMPLATE)?;
    for name in ["reading", "films"] {
        std::fs::write(
            vault.path().join(format!("bases/{name}.base")),
            format!("filters: file.inFolder(\"data/{name}\")\n"),
        )?;
        std::fs::write(
            vault.path().join(format!("bases/{name}.md")),
            "---\nkey_prefix: BOOK\nkey_format: '{key_prefix}-{key_id}'\nkey_prefixes:\n  BOOK: 0\n\
             last_create: t0\nlast_update: t0\nprimary: sqlite\nsecondary: none\ntemplate: '[[templates/reading]]'\n---\n",
        )?;
    }
    let mut config = Config::try_from(vec![vault.path().to_path_buf()])?;
    config.vaults[0].state_directory = Some(state.path().to_path_buf());
    config.vaults[0].git.enabled = false;
    let server = ContextOsServer::try_from(config)?;
    for name in ["reading", "films"] {
        let path = path_of(&server, &format!("data/{name}/one.md"))?;
        RecordStore::write(
            server.records.as_ref(),
            &write(path, WriteContent::Text("---\nid: one\n---\n".to_owned().into())),
        )?;
    }
    Ok((vault, state, server))
}

fn path_of(server: &ContextOsServer, relative: &str) -> Result<VaultPath, BoxError> {
    Ok(VaultPath::try_from(VaultPathInput {
        roots: &server.roots,
        raw: relative,
    })?)
}

fn write(path: VaultPath, content: WriteContent) -> WriteMutation {
    WriteMutation {
        path,
        content,
        expected_hash: None,
        force: false,
        origin: Origin::Tool("test".to_owned()),
    }
}

fn code(error: &RecordStoreError) -> &str {
    match error {
        RecordStoreError::Refused { code, .. } => code,
        _ => "",
    }
}

#[test]
fn a_folder_holding_the_records_of_two_bases_is_not_deleted_as_one() -> Result<(), BoxError> {
    let (_vault, _state, server) = two_bases()?;
    let records: &VaultRecords = &server.records;
    let request = DeleteMutation {
        path: path_of(&server, "data")?,
        mode: DeleteMode::HardRecursive,
        origin: Origin::Tool("test".to_owned()),
    };

    let refused = RecordStore::delete_folder(records, &request).err().ok_or("deleted")?;

    assert_eq!(code(&refused), "records/folder-spans-bases");
    assert_eq!(
        RecordStore::list(records, path_of(&server, "data")?.root_id())?.len(),
        2
    );
    Ok(())
}

#[test]
fn content_that_is_not_text_cannot_be_held_as_a_record() -> Result<(), BoxError> {
    let (_vault, _state, server) = two_bases()?;
    let request = write(
        path_of(&server, "data/reading/two.md")?,
        WriteContent::Binary(vec![0xff, 0xfe]),
    );

    let refused = RecordStore::write(server.records.as_ref(), &request)
        .err()
        .ok_or("written")?;

    assert_eq!(code(&refused), "records/unrepresentable");
    Ok(())
}
