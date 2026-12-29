//! A folder of records asked for once.

use contextos_core::{
    FolderQuery, FolderRecords, HeldRecord, Origin, RecordContent, RecordForm, RecordStore, VaultPath, VaultPathInput,
    WriteContent, WriteMutation,
};
use contextos_obsidian::FrontmatterDocument;

use std::sync::Arc;

use crate::record_store::DerivedReads;
use crate::{Config, ContextOsServer};

type BoxError = Box<dyn std::error::Error>;

const TEMPLATE: &str =
    "---\ntype: book\ncolumns:\n  state: {type: text}\n  pages: {type: integer}\n  authors: {type: list}\n---\n";

const SIDECAR: &str = "---\nkey_prefix: BOOK\nkey_format: '{key_prefix}-{key_id}'\nkey_prefixes:\n  BOOK: 0\n\
                       last_create: t0\nlast_update: t0\nprimary: sqlite\nsecondary: none\n\
                       template: '[[templates/reading]]'\n---\n";

/// A vault with the base of readings in SQLite.
struct Vault {
    directory: tempfile::TempDir,
    _state: tempfile::TempDir,
    server: ContextOsServer,
}

impl Vault {
    fn holding(records: &[&str]) -> Result<Self, BoxError> {
        let directory = tempfile::Builder::new().prefix("vault").tempdir()?;
        let state = tempfile::tempdir()?;
        for folder in ["templates", "memory"] {
            std::fs::create_dir(directory.path().join(folder))?;
        }
        std::fs::write(directory.path().join("templates/reading.md"), TEMPLATE)?;
        std::fs::write(
            directory.path().join("memory/reading.base"),
            "filters: file.inFolder(\"memory/reading\")\n",
        )?;
        std::fs::write(directory.path().join("memory/reading.md"), SIDECAR)?;
        let mut config = Config::try_from(vec![directory.path().to_path_buf()])?;
        config.vaults[0].state_directory = Some(state.path().join("state"));
        config.vaults[0].sqlite_directory = Some(state.path().join("sqlite"));
        config.vaults[0].git.enabled = false;
        let vault = Self {
            server: ContextOsServer::try_from(config)?,
            directory,
            _state: state,
        };
        for record in records {
            vault.write(record)?;
        }
        Ok(vault)
    }

    fn path(&self, relative: &str) -> Result<VaultPath, BoxError> {
        Ok(VaultPath::try_from(VaultPathInput {
            roots: &self.server.roots,
            raw: relative,
        })?)
    }

    fn write(&self, relative: &str) -> Result<(), BoxError> {
        let stem = relative.rsplit('/').next().unwrap_or(relative).trim_end_matches(".md");
        let note =
            format!("---\npages: 12\nid: {stem}\nstate: next\nauthors:\n- '[[{stem}]]'\n---\nBody of {stem} #tag.\n");
        let store = self.server.records.as_ref();
        let path = self.path(relative)?;
        let expected_hash = store.read(&path)?.map(|held| held.entry.content_hash);
        RecordStore::write(
            store,
            &WriteMutation {
                path,
                content: WriteContent::Text(note.into()),
                expected_hash,
                force: false,
                origin: Origin::Tool("test".to_owned()),
            },
        )?;
        Ok(())
    }

    /// The folder's records in the order of their paths.
    fn read_folder(
        &self,
        folder: &str,
        includes_subfolders: bool,
        form: RecordForm,
    ) -> Result<Vec<HeldRecord>, BoxError> {
        let folder = self.path(folder)?;
        let answer = self.server.records.read_folder(&FolderQuery {
            folder: &folder,
            includes_subfolders,
            form,
        })?;
        let FolderRecords::Read(mut records) = answer else {
            return Err("the folder was not read at once".into());
        };
        records.sort_by(|left, right| left.entry.path.cmp(&right.entry.path));
        Ok(records)
    }
}

fn paths(records: &[HeldRecord]) -> Vec<&str> {
    records.iter().map(|record| record.entry.path.as_str()).collect()
}

const ONE: &str = "memory/reading/book-001.md";
const TWO: &str = "memory/reading/shelf/book-002.md";

#[test]
fn a_folder_of_records_is_handed_over_as_a_parse_of_each_records_note_would_give_it() -> Result<(), BoxError> {
    let vault = Vault::holding(&[ONE, TWO])?;

    let records = vault.read_folder("memory/reading", true, RecordForm::Fields)?;

    assert_eq!(paths(&records), [ONE, TWO]);
    for record in records {
        let single = vault
            .server
            .records
            .read(&vault.path(&record.entry.path)?)?
            .ok_or("no record")?;
        let parsed = FrontmatterDocument::try_from(single.content.as_str())?;
        assert_eq!(record.entry, single.entry);
        let RecordContent::Fields { fields, body } = record.content else {
            return Err("asked for fields".into());
        };
        assert_eq!(body, parsed.body());
        // The order of the fields is part of what a reader sees.
        assert_eq!(
            fields.iter().collect::<Vec<_>>(),
            parsed.frontmatter().iter().collect::<Vec<_>>()
        );
    }
    Ok(())
}

#[test]
fn a_folder_of_a_base_that_cannot_be_served_is_refused_and_never_handed_over_empty() -> Result<(), BoxError> {
    let vault = Vault::holding(&[ONE])?;
    std::fs::write(
        vault.directory.path().join("templates/reading.md"),
        "---\ntype: book\ncolumns:\n  state: {type: integer}\n---\n",
    )?;

    for folder in ["memory/reading", "memory/reading/shelf"] {
        let folder = vault.path(folder)?;
        let refused = vault.server.records.read_folder(&FolderQuery {
            folder: &folder,
            includes_subfolders: true,
            form: RecordForm::Fields,
        });
        assert_eq!(refused.err().map(|error| error.code()), Some("records/column-changed"));
    }
    Ok(())
}

#[test]
fn a_record_written_between_two_reads_of_its_folder_is_seen_by_the_second() -> Result<(), BoxError> {
    let vault = Vault::holding(&[ONE])?;
    assert_eq!(
        paths(&vault.read_folder("memory/reading", true, RecordForm::Fields)?),
        [ONE]
    );

    vault.write(TWO)?;

    assert_eq!(
        paths(&vault.read_folder("memory/reading", true, RecordForm::Fields)?),
        [ONE, TWO]
    );
    Ok(())
}

#[test]
fn the_note_text_of_a_folders_records_is_that_of_a_single_read_of_each() -> Result<(), BoxError> {
    let vault = Vault::holding(&[ONE, TWO])?;

    for record in vault.read_folder("memory", true, RecordForm::Text)? {
        let single = vault
            .server
            .records
            .read(&vault.path(&record.entry.path)?)?
            .ok_or("no record")?;
        assert_eq!(record.entry, single.entry);
        assert_eq!(record.content, RecordContent::Text(single.content));
    }
    Ok(())
}

#[test]
fn only_the_records_asked_for_are_handed_over() -> Result<(), BoxError> {
    let vault = Vault::holding(&[ONE, TWO])?;
    std::fs::create_dir(vault.directory.path().join("notes"))?;
    let asked = |folder, subfolders| -> Result<Vec<String>, BoxError> {
        Ok(vault
            .read_folder(folder, subfolders, RecordForm::Fields)?
            .into_iter()
            .map(|record| record.entry.path)
            .collect())
    };

    assert_eq!(asked("memory/reading", false)?, [ONE]);
    assert_eq!(asked("memory/reading/shelf", true)?, [TWO]);
    assert_eq!(asked("memory", false)?, Vec::<String>::new());
    assert_eq!(asked("notes", true)?, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_folder_is_read_with_one_look_at_the_bases_however_many_records_it_holds() -> Result<(), BoxError> {
    let records: Vec<String> = (1..=12)
        .map(|number| format!("memory/reading/book-{number:03}.md"))
        .collect();
    let vault = Vault::holding(&records.iter().map(String::as_str).collect::<Vec<_>>())?;
    let looks = || -> Result<usize, BoxError> {
        let (_, catalogue) = vault.server.records.catalogue(vault.path("memory")?.root_id())?;
        Ok(catalogue.refreshes)
    };
    let before = looks()?;

    assert_eq!(vault.read_folder("memory/reading", true, RecordForm::Fields)?.len(), 12);

    assert_eq!(looks()?, before + 1);
    Ok(())
}

#[test]
fn a_record_whose_path_is_now_a_new_bases_sidecar_is_not_handed_over() -> Result<(), BoxError> {
    let vault = Vault::holding(&[ONE, TWO])?;
    // Made outside the server, so no one has been told of it.
    std::fs::create_dir(vault.directory.path().join("memory/reading"))?;
    std::fs::write(vault.directory.path().join("memory/reading/book-001.base"), "")?;
    assert_eq!(vault.server.records.read(&vault.path(ONE)?)?, None);

    assert_eq!(
        paths(&vault.read_folder("memory/reading", true, RecordForm::Fields)?),
        [TWO]
    );
    Ok(())
}

#[test]
fn the_servers_own_readers_read_a_folder_at_once_too_and_fall_back_to_files_only_when_they_read_refused_ones()
-> Result<(), BoxError> {
    let vault = Vault::holding(&[ONE])?;
    let derived = |files_where_refused| DerivedReads {
        records: Arc::clone(&vault.server.records),
        files_where_refused,
    };
    let folder = vault.path("memory/reading")?;
    let query = FolderQuery {
        folder: &folder,
        includes_subfolders: true,
        form: RecordForm::Fields,
    };

    for files_where_refused in [false, true] {
        let FolderRecords::Read(records) = derived(files_where_refused).read_folder(&query)? else {
            return Err("not read at once".into());
        };
        assert_eq!(paths(&records), [ONE]);
    }

    std::fs::write(
        vault.directory.path().join("templates/reading.md"),
        "---\ntype: book\ncolumns:\n  state: {type: integer}\n---\n",
    )?;
    assert_eq!(
        derived(false).read_folder(&query).err().map(|error| error.code()),
        Some("records/column-changed")
    );
    assert_eq!(derived(true).read_folder(&query)?, FolderRecords::ReadSingly);
    Ok(())
}
