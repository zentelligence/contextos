//! What one query asks of the record store.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use contextos_core::{
    DeleteMutation, DeleteOutcome, FolderQuery, FolderRecords, MoveMutation, MoveOutcome, Origin, RecordEntry,
    RecordScope, RecordStore, RecordStoreError, RecordText, VaultPath, VaultPathInput, VaultRootId, WriteContent,
    WriteMutation, WriteOutcome,
};
use contextos_fs::{Filesystem, FilesystemConfig, FsLimits, default_hidden_patterns};
use contextos_obsidian::{QueryDefinition, QueryFormat};
use serde_json::{Value, json};

use super::row::BodyUses;
use super::{QueryOutcome, run};
use crate::record_store::VaultRecords;
use crate::{Config, ContextOsServer};

type BoxError = Box<dyn std::error::Error>;

const SIDECAR: &str = "---\nkey_prefix: BOOK\nkey_format: '{key_prefix}-{key_id}'\nkey_prefixes:\n  BOOK: 0\n\
                       last_create: t0\nlast_update: t0\nprimary: sqlite\nsecondary: none\n\
                       template: '[[templates/reading]]'\n---\n";

/// The record store, counting the questions it is asked about single records and about every record there is.
#[derive(Debug)]
struct Counting {
    store: Arc<VaultRecords>,
    singly: AtomicUsize,
    /// Whether it has no way to read a folder at once.
    one_by_one: bool,
}

impl RecordStore for Counting {
    fn scope(&self, path: &VaultPath) -> Result<Option<RecordScope>, RecordStoreError> {
        self.store.scope(path)
    }

    fn read(&self, path: &VaultPath) -> Result<Option<RecordText>, RecordStoreError> {
        if std::path::Path::new(&path.portable_relative())
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        {
            self.singly.fetch_add(1, Ordering::SeqCst);
        }
        self.store.read(path)
    }

    fn read_folder(&self, query: &FolderQuery<'_>) -> Result<FolderRecords, RecordStoreError> {
        if self.one_by_one {
            return Ok(FolderRecords::ReadSingly);
        }
        self.store.read_folder(query)
    }

    fn list(&self, root: VaultRootId) -> Result<Vec<RecordEntry>, RecordStoreError> {
        self.singly.fetch_add(1, Ordering::SeqCst);
        self.store.list(root)
    }

    fn write(&self, request: &WriteMutation) -> Result<WriteOutcome, RecordStoreError> {
        self.store.write(request)
    }

    fn delete(&self, request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError> {
        self.store.delete(request)
    }

    fn move_record(&self, request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError> {
        self.store.move_record(request)
    }

    fn delete_folder(&self, request: &DeleteMutation) -> Result<DeleteOutcome, RecordStoreError> {
        self.store.delete_folder(request)
    }

    fn move_folder(&self, request: &MoveMutation) -> Result<MoveOutcome, RecordStoreError> {
        self.store.move_folder(request)
    }
}

/// A vault with three records in SQLite.
struct Records {
    _vault: tempfile::TempDir,
    _state: tempfile::TempDir,
    server: ContextOsServer,
}

impl Records {
    fn new() -> Result<Self, BoxError> {
        let vault = tempfile::Builder::new().prefix("vault").tempdir()?;
        let state = tempfile::tempdir()?;
        for folder in ["templates", "memory"] {
            std::fs::create_dir(vault.path().join(folder))?;
        }
        std::fs::write(
            vault.path().join("templates/reading.md"),
            "---\ntype: book\ncolumns:\n  state: {type: text}\n---\n",
        )?;
        std::fs::write(
            vault.path().join("memory/reading.base"),
            "filters: file.inFolder(\"memory/reading\")\n",
        )?;
        std::fs::write(vault.path().join("memory/reading.md"), SIDECAR)?;
        let mut config = Config::try_from(vec![vault.path().to_path_buf()])?;
        config.vaults[0].state_directory = Some(state.path().join("state"));
        config.vaults[0].sqlite_directory = Some(state.path().join("sqlite"));
        config.vaults[0].git.enabled = false;
        let server = ContextOsServer::try_from(config)?;
        for number in 1..=3 {
            let path = VaultPath::try_from(VaultPathInput {
                roots: &server.roots,
                raw: &format!("memory/reading/book-{number}.md"),
            })?;
            let note = format!("---\nid: book-{number}\nstate: next\n---\nText #t{number} [[a]] ![[b]]\n");
            server.records.write(&WriteMutation {
                path,
                content: WriteContent::Text(note.into()),
                expected_hash: None,
                force: false,
                origin: Origin::Tool("test".to_owned()),
            })?;
        }
        Ok(Self {
            _vault: vault,
            _state: state,
            server,
        })
    }

    /// The answer to `definition`, with how many questions about single records and listings it took.
    fn query(&self, definition: Value, one_by_one: bool) -> Result<(QueryOutcome, usize), BoxError> {
        let counting = Arc::new(Counting {
            store: Arc::clone(&self.server.records),
            singly: AtomicUsize::new(0),
            one_by_one,
        });
        let filesystem = Filesystem::try_from(FilesystemConfig {
            roots: self.server.roots.as_ref().clone(),
            limits: vec![FsLimits {
                max_read_bytes: 1024 * 1024,
                max_batch_files: 50,
            }],
            hidden: vec![default_hidden_patterns()],
            atomic_write_guard: None,
        })?
        .with_record_store(Arc::clone(&counting) as _);
        let Value::Object(definition) = definition else {
            return Err("not an object".into());
        };
        let root = VaultPath::try_from(VaultPathInput {
            roots: &self.server.roots,
            raw: "memory",
        })?
        .root_id();
        let outcome = run(
            &filesystem,
            &self.server.roots,
            root,
            &QueryDefinition::from_inline(&definition)?,
            QueryFormat::Json,
            &[],
        )?;
        Ok((outcome, counting.singly.load(Ordering::SeqCst)))
    }
}

#[test]
fn a_query_over_records_neither_lists_them_first_nor_reads_them_one_at_a_time() -> Result<(), BoxError> {
    let records = Records::new()?;

    let (outcome, singly) = records.query(
        json!({"filters": "file.inFolder(\"memory/reading\")", "order": ["id", "state", "file.tags"]}),
        false,
    )?;

    assert_eq!(outcome.matched, 3, "{}", outcome.content);
    assert!(outcome.content.contains("t3"), "{}", outcome.content);
    assert_eq!(singly, 0);
    Ok(())
}

#[test]
fn a_record_has_the_same_hashes_sizes_and_times_read_with_its_folder_as_read_alone() -> Result<(), BoxError> {
    let records = Records::new()?;
    let definition = json!({
        "filters": "file.inFolder(\"memory/reading\")",
        "order": ["file.path", "file.size", "file.ctime", "file.mtime", "file.tags", "file.links", "file.embeds",
                  "file.properties"],
    });

    let (together, _) = records.query(definition.clone(), false)?;
    let (alone, singly) = records.query(definition, true)?;

    assert!(singly >= 3, "read with the folder all the same");
    assert_eq!(together.content, alone.content);
    assert_eq!(together.matched, 3);
    Ok(())
}

#[test]
fn only_what_a_query_names_is_worked_out_from_each_body() -> Result<(), BoxError> {
    let uses = |definition: Value| -> Result<(bool, bool, bool), BoxError> {
        let Value::Object(definition) = definition else {
            return Err("not an object".into());
        };
        let uses = BodyUses::from(&QueryDefinition::from_inline(&definition)?);
        Ok((uses.tags, uses.links, uses.embeds))
    };

    let plain = json!({"filters": "file.inFolder(\"memory\") && tags.contains(\"a\")", "order": ["id", "links"]});
    assert_eq!(uses(plain)?, (false, false, false));
    let filtered = json!({"filters": {"or": ["file.hasTag(\"a\")"]}, "order": ["file.links"]});
    assert_eq!(uses(filtered)?, (true, true, false));
    let sorted = json!({"order": ["id"], "sort": [{"property": "file.embeds"}]});
    assert_eq!(uses(sorted)?, (false, false, true));
    let formula = json!({"order": ["formula.f"], "formulas": {"f": "file.tags"}});
    assert_eq!(uses(formula)?, (true, false, false));
    Ok(())
}
