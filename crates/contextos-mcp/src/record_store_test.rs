//! Refusals no tool call can reach: the tools neither delete a folder with its files nor write bytes as a record, but
//! other callers of the store may.

use contextos_core::{
    DeleteMode, DeleteMutation, Origin, RecordStanding, RecordStore, RecordStoreError, VaultPath, VaultPathInput,
    WriteContent, WriteMutation,
};
use contextos_records::{Access, RecordColumns, VaultDatabase};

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
    config.vaults[0].state_directory = Some(state.path().join("state"));
    config.vaults[0].sqlite_directory = Some(state.path().join("sqlite"));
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

/// A database that cannot be read must never be answered for with "there is none", or a new base would be given
/// another in its place.
#[test]
fn a_database_that_cannot_be_read_is_never_replaced_for_a_new_base() -> Result<(), BoxError> {
    let (vault, state, server) = two_bases()?;
    let database = state.path().join("sqlite/bases.sqlite");
    std::fs::write(&database, "not a database")?;
    std::fs::write(
        vault.path().join("bases/games.base"),
        "filters: file.inFolder(\"data/games\")\n",
    )?;
    let sidecar = std::fs::read_to_string(vault.path().join("bases/films.md"))?
        .split_inclusive('\n')
        .filter(|line| !line.starts_with("base_id"))
        .collect::<String>();
    std::fs::write(vault.path().join("bases/games.md"), sidecar)?;

    let request = write(
        path_of(&server, "data/games/one.md")?,
        WriteContent::Text("---\nid: one\n---\n".to_owned().into()),
    );
    RecordStore::scope(server.records.as_ref(), &path_of(&server, "bases/games.base")?)?;
    server
        .records
        .check_base(&path_of(&server, "bases/games.base")?)
        .err()
        .ok_or("served")?;
    let refused = RecordStore::write(server.records.as_ref(), &request)
        .err()
        .ok_or("written")?;

    assert_eq!(code(&refused), "records/database-damaged");
    assert_eq!(std::fs::read(&database)?, b"not a database");
    Ok(())
}

/// A base over `data`, with a narrower base of `data/narrow` whose two files lie in `data`, added once the wider
/// one's database held rows where the narrower folder, a managed index, and that sidecar now are.
fn nested_bases() -> Result<(tempfile::TempDir, tempfile::TempDir, ContextOsServer), BoxError> {
    let vault = tempfile::Builder::new().prefix("vault").tempdir()?;
    let state = tempfile::tempdir()?;
    for folder in ["templates", "bases", "data/narrow"] {
        std::fs::create_dir_all(vault.path().join(folder))?;
    }
    std::fs::write(vault.path().join("templates/reading.md"), TEMPLATE)?;
    let sidecar = "---\nkey_prefix: BOOK\nkey_format: '{key_prefix}-{key_id}'\nkey_prefixes:\n  BOOK: 0\n\
         last_create: t0\nlast_update: t0\nprimary: sqlite\nsecondary: none\ntemplate: '[[templates/reading]]'\n---\n";
    std::fs::write(
        vault.path().join("bases/wide.base"),
        "filters: file.inFolder(\"data\")\n",
    )?;
    std::fs::write(vault.path().join("bases/wide.md"), sidecar)?;
    let mut config = Config::try_from(vec![vault.path().to_path_buf()])?;
    config.vaults[0].state_directory = Some(state.path().join("state"));
    config.vaults[0].sqlite_directory = Some(state.path().join("sqlite"));
    config.vaults[0].git.enabled = false;
    let server = ContextOsServer::try_from(config)?;
    for path in ["data/one.md", "data/two.md", "data/three.md", "data/narrow/four.md"] {
        RecordStore::write(
            server.records.as_ref(),
            &write(
                path_of(&server, path)?,
                WriteContent::Text("---\nid: a\n---\n".replace('a', &path.replace('/', "-")).into()),
            ),
        )?;
    }
    let template = serde_json::json!({"columns": {"state": {"type": "text"}}});
    let columns = RecordColumns::try_from(template.as_object().ok_or("not a map")?)?;
    let mut register = VaultDatabase::open(&state.path().join("sqlite"), Access::Change)?;
    let id = register.base_at("bases/wide.base")?.ok_or("not registered")?.base.id;
    let mut database = register.records_of(&id, &columns)?;
    database.move_record("data/two.md", "data/index.md")?;
    database.move_record("data/three.md", "data/films.md")?;
    std::fs::write(
        vault.path().join("data/films.base"),
        "filters: file.inFolder(\"data/narrow\")\n",
    )?;
    std::fs::write(vault.path().join("data/films.md"), sidecar)?;
    // Started again, as a base made outside the server is found.
    drop(server);
    let mut config = Config::try_from(vec![vault.path().to_path_buf()])?;
    config.vaults[0].state_directory = Some(state.path().join("state"));
    config.vaults[0].sqlite_directory = Some(state.path().join("sqlite"));
    config.vaults[0].git.enabled = false;
    let server = ContextOsServer::try_from(config)?;
    Ok((vault, state, server))
}

#[test]
fn how_records_stand_to_a_path_is_what_the_listing_says() -> Result<(), BoxError> {
    let (_vault, _state, server) = nested_bases()?;
    let root = path_of(&server, "data/one.md")?.root_id();
    let records = server.records.as_ref();
    let listed = records.list(root)?;

    assert_eq!(
        listed.iter().map(|entry| entry.path.as_str()).collect::<Vec<_>>(),
        ["data/one.md"]
    );
    for relative in [
        "data",
        "data/one.md",
        "data/one.md/below",
        "data/index.md",
        "data/index.md/below",
        "data/films.md",
        "data/narrow",
        "data/narrow/four.md",
        "elsewhere",
    ] {
        let folded = listed.iter().fold(RecordStanding::default(), |standing, record| {
            standing.including(&record.path, relative)
        });
        assert_eq!(records.standing(&path_of(&server, relative)?)?, folded, "{relative}");
    }
    Ok(())
}
