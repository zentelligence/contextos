//! A folder of records asked for once.

use contextos_core::{
    FolderQuery, FolderRecords, HeldRecord, NoSubstrateServices, Origin, RecordContent, RecordForm, RecordStore,
    VaultPath, VaultPathInput, WriteContent, WriteMutation,
};
use contextos_obsidian::FrontmatterDocument;

use std::sync::Arc;

use contextos_fs::{ListDirectoryRequest, ListDirectoryWithSizesRequest, SortBy};

use crate::record_store::DerivedReads;
use crate::record_store::folder::ASKED;
use crate::{Config, ContextOsServer};

type BoxError = Box<dyn std::error::Error>;

const TEMPLATE: &str =
    "---\ntype: book\ncolumns:\n  state: {type: text}\n  pages: {type: integer}\n  authors: {type: list}\n---\n";

pub(in crate::record_store) const SIDECAR: &str = "---\nkey_prefix: BOOK\nkey_format: '{key_prefix}-{key_id}'\nkey_prefixes:\n  BOOK: 0\n\
                       last_create: t0\nlast_update: t0\nprimary: sqlite\nsecondary: none\n\
                       template: '[[templates/reading]]'\n---\n";

/// A vault with the base of readings in SQLite.
pub(in crate::record_store) struct Vault {
    pub(in crate::record_store) directory: tempfile::TempDir,
    state: tempfile::TempDir,
    pub(in crate::record_store) server: ContextOsServer,
}

impl Vault {
    pub(in crate::record_store) fn holding(records: &[&str]) -> Result<Self, BoxError> {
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
            state,
        };
        for record in records {
            vault.write(record)?;
        }
        Ok(vault)
    }

    pub(in crate::record_store) fn path(&self, relative: &str) -> Result<VaultPath, BoxError> {
        Ok(VaultPath::try_from(VaultPathInput {
            roots: &self.server.roots,
            raw: relative,
        })?)
    }

    /// The file of the vault's database.
    pub(in crate::record_store) fn database_file(&self) -> std::path::PathBuf {
        contextos_records::database_file(&self.state.path().join("sqlite"))
    }

    pub(in crate::record_store) fn write(&self, relative: &str) -> Result<(), BoxError> {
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
        let FolderRecords::Read { mut records, .. } = answer else {
            return Err("the folder was not read at once".into());
        };
        records.sort_by(|left, right| left.entry.path.cmp(&right.entry.path));
        Ok(records)
    }
}

fn paths(records: &[HeldRecord]) -> Vec<&str> {
    records.iter().map(|record| record.entry.path.as_str()).collect()
}

pub(in crate::record_store) const ONE: &str = "memory/reading/book-001.md";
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
        let FolderRecords::Read { records, .. } = derived(files_where_refused).read_folder(&query)? else {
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
    let FolderRecords::Read { records, left_out } = derived(true).read_folder(&query)? else {
        return Err("not read at once".into());
    };
    assert_eq!(paths(&records), Vec::<&str>::new());
    let named: Vec<_> = left_out
        .iter()
        .map(|base| (base.base.as_str(), base.error.code()))
        .collect();
    assert_eq!(named, [("memory/reading.base", "records/column-changed")]);
    Ok(())
}

/// A second base, of the shelf beside the readings, with one record.
const SHELF: &str = "memory/shelf/book-003.md";

fn vault_with_two_bases() -> Result<Vault, BoxError> {
    let vault = Vault::holding(&[ONE, TWO])?;
    let memory = vault.directory.path().join("memory");
    std::fs::write(memory.join("shelf.base"), "filters: file.inFolder(\"memory/shelf\")\n")?;
    std::fs::write(memory.join("shelf.md"), SIDECAR)?;
    // Made outside the server, so it is told of it.
    let root = vault.path("memory")?.root_id();
    vault.server.records.catalogue(root)?.1.watch("memory/shelf.base");
    vault.write(SHELF)?;
    Ok(vault)
}

#[test]
fn an_index_refresh_of_a_folder_touches_only_the_bases_that_reach_it_and_each_once() -> Result<(), BoxError> {
    let vault = vault_with_two_bases()?;
    let index = vault.server.indexes[0].as_ref().ok_or("no index service")?;
    let asked = |folder: &str| -> Result<Vec<String>, BoxError> {
        let folder = vault.path(folder)?;
        let origin = || Origin::Tool("test".to_owned());
        // Written first, so that what is counted is the listing and not the search for a missing index.
        index.rebuild_report(&folder, origin(), false, &NoSubstrateServices)?;
        ASKED.with_borrow_mut(Vec::clear);
        index.rebuild_report(&folder, origin(), true, &NoSubstrateServices)?;
        Ok(ASKED.with_borrow_mut(std::mem::take))
    };

    assert_eq!(asked("memory/shelf")?, ["memory/shelf.base"]);
    // The folder itself and the folder below it are each listed once.
    assert_eq!(asked("memory/reading")?, ["memory/reading.base", "memory/reading.base"]);
    Ok(())
}

#[test]
fn a_listing_takes_the_records_directly_in_the_folder_and_only_names_the_folders_below() -> Result<(), BoxError> {
    let vault = vault_with_two_bases()?;
    let listed = |folder: &str| -> Result<(Vec<String>, Vec<String>), BoxError> {
        let contents = vault
            .server
            .records
            .list_folder(&vault.path(folder)?)?
            .ok_or("not listed at once")?;
        let records = contents.records.into_iter().map(|record| record.entry.path).collect();
        Ok((records, contents.folders.into_iter().collect()))
    };
    let named = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();

    assert_eq!(listed("memory")?, (Vec::new(), named(&["reading", "shelf"])));
    assert_eq!(listed("memory/reading")?, (named(&[ONE]), named(&["shelf"])));
    assert_eq!(listed("memory/shelf")?, (named(&[SHELF]), Vec::new()));
    assert_eq!(listed("templates")?, (Vec::new(), Vec::new()));
    Ok(())
}

#[test]
fn a_listing_leaves_out_a_base_below_that_cannot_be_served_and_refuses_the_folder_of_one() -> Result<(), BoxError> {
    let vault = vault_with_two_bases()?;
    let derived = DerivedReads {
        records: Arc::clone(&vault.server.records),
        files_where_refused: false,
    };
    std::fs::write(
        vault.directory.path().join("memory/shelf.md"),
        SIDECAR.replace("templates/reading", "templates/none"),
    )?;
    let above = vault.path("memory")?;
    let refused = vault.path("memory/shelf")?;

    let contents = vault.server.records.list_folder(&above)?.ok_or("not listed at once")?;
    assert_eq!(contents.folders.into_iter().collect::<Vec<_>>(), ["reading"]);
    assert!(vault.server.records.list_folder(&refused).is_err());
    // The server's own readers then list what is on disk, and are told that this may not be all.
    let listed = derived.list_folder(&refused)?.ok_or("not listed at once")?;
    assert!(listed.records.is_empty() && listed.folders.is_empty() && listed.unread.is_some());
    Ok(())
}

#[test]
fn listing_a_directory_asks_only_about_the_bases_that_reach_it() -> Result<(), BoxError> {
    let vault = vault_with_two_bases()?;
    let asked = |folder: &str, with_sizes: bool| -> Result<(Vec<String>, Vec<String>), BoxError> {
        let path = vault.path(folder)?;
        ASKED.with_borrow_mut(Vec::clear);
        let listing = if with_sizes {
            vault
                .server
                .filesystem
                .list_directory_with_sizes(&ListDirectoryWithSizesRequest {
                    path,
                    sort_by: SortBy::Name,
                })?
        } else {
            vault.server.filesystem.list_directory(&ListDirectoryRequest { path })?
        };
        let names = listing.entries.into_iter().map(|entry| entry.name).collect();
        Ok((names, ASKED.with_borrow_mut(std::mem::take)))
    };

    for with_sizes in [false, true] {
        let (names, bases) = asked("memory/reading", with_sizes)?;
        assert_eq!(names, ["shelf", "book-001.md"], "with_sizes={with_sizes}");
        assert_eq!(bases, ["memory/reading.base"], "with_sizes={with_sizes}");
        assert_eq!(asked("templates", with_sizes)?.1, Vec::<String>::new());
    }
    Ok(())
}
