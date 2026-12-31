//! A temporary vault with a base that keeps its records in SQLite, and the MCP calls the record contract tests share.
//!
//! Every server built here keeps its state and its database in temporary directories outside the vault, so no test
//! reaches the operator's home directory and the database can be looked at, removed, or left behind by a moved vault.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use contextos_mcp::{Config, ContextOsServer};
use contextos_records::{Access, BaseRole, VaultDatabase};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};

pub use super::git_harness::call;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub const READING_BASE: &str =
    "filters: file.inFolder(\"memory/reading\")\nviews:\n- type: table\n  name: All\n  order: [id, state, pages]\n";
pub const TEMPLATE: &str = "---\ntype: book\ncolumns:\n  state: {type: text, required: true}\n  pages: {type: integer}\n  authors: {type: list}\n  due: {type: date}\n---\n";

/// A keyed sidecar with the series `BOOK` at `counter`, followed by `declaration`.
pub fn sidecar(counter: u64, declaration: &str) -> String {
    format!(
        "---\nkey_prefix: BOOK\nkey_format: \"{{key_prefix}}-{{key_id}}\"\nkey_prefixes:\n  BOOK: {counter}\nlast_create: t0\nlast_update: t0\n{declaration}---\n![[reading.base|reading]]\n"
    )
}

pub const SQLITE: &str = "primary: sqlite\ntemplate: '[[templates/reading]]'\n";

pub struct RecordVault {
    pub vault: tempfile::TempDir,
    pub state: tempfile::TempDir,
    /// Holds the vault's one database, `bases.sqlite`.
    pub sqlite: tempfile::TempDir,
}

impl RecordVault {
    /// A vault holding the reading base, declared with `declaration`, and its template.
    pub fn declared(declaration: &str) -> Result<Self, BoxError> {
        let vault = Self::empty()?;
        vault.put("templates/reading.md", TEMPLATE)?;
        vault.put("memory/reading.base", READING_BASE)?;
        vault.put("memory/reading.md", &sidecar(0, declaration))?;
        Ok(vault)
    }

    pub fn sqlite() -> Result<Self, BoxError> {
        Self::declared(SQLITE)
    }

    pub fn empty() -> Result<Self, BoxError> {
        Ok(Self {
            vault: tempfile::Builder::new().prefix("vault").tempdir()?,
            state: tempfile::Builder::new().prefix("state").tempdir()?,
            sqlite: tempfile::Builder::new().prefix("sqlite").tempdir()?,
        })
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.vault.path().join(relative)
    }

    pub fn put(&self, relative: &str, content: &str) -> Result<(), BoxError> {
        let path = self.path(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        Ok(std::fs::write(path, content)?)
    }

    pub fn file(&self, relative: &str) -> Result<String, BoxError> {
        Ok(std::fs::read_to_string(self.path(relative))?)
    }

    /// The configuration of a server over `vault` keeping its state in `state` and its database in `sqlite`, with
    /// managed indexes and operation logging on and Git off.
    pub fn config(vault: &Path, state: &Path, sqlite: &Path) -> Result<Config, BoxError> {
        let mut config = Config::try_from(vec![vault.to_path_buf()])?;
        config.vaults[0].state_directory = Some(state.to_path_buf());
        config.vaults[0].sqlite_directory = Some(sqlite.to_path_buf());
        config.vaults[0].git.enabled = false;
        Ok(config)
    }

    /// The configuration of a server over this vault and its two folders.
    pub fn configured(&self) -> Result<Config, BoxError> {
        Self::config(self.vault.path(), self.state.path(), self.sqlite.path())
    }

    pub fn server(&self) -> Result<ContextOsServer, BoxError> {
        Ok(ContextOsServer::try_from(self.configured()?)?)
    }

    /// The id the sidecar at `relative` holds.
    pub fn base_id(&self, relative: &str) -> Result<String, BoxError> {
        self.file(relative)?
            .lines()
            .find_map(|line| line.strip_prefix("base_id:"))
            .map(|id| id.trim().trim_matches(['\'', '"']).to_owned())
            .ok_or_else(|| format!("no base_id in {relative}").into())
    }

    /// Renames a file or folder of the vault as anything outside the server would.
    pub fn rename(&self, from: &str, to: &str) -> Result<(), BoxError> {
        if let Some(parent) = self.path(to).parent() {
            std::fs::create_dir_all(parent)?;
        }
        Ok(std::fs::rename(self.path(from), self.path(to))?)
    }

    /// Where the vault's database is, whether or not it is there.
    pub fn database(&self) -> PathBuf {
        contextos_records::database_file(self.sqlite.path())
    }

    /// Removes the database while `server` runs, returning the server to go on with. That is the same one, except on
    /// Windows, where a file that is open cannot be removed: there the server is stopped first, and `start` makes
    /// the next.
    pub fn lose_under(
        &self,
        server: ContextOsServer,
        start: impl FnOnce(&Self) -> Result<ContextOsServer, BoxError>,
    ) -> Result<ContextOsServer, BoxError> {
        if cfg!(windows) {
            drop(server);
            std::fs::remove_file(self.database())?;
            return start(self);
        }
        std::fs::remove_file(self.database())?;
        Ok(server)
    }

    /// Every base the database registers, as its path, id, role, and whether it holds records, in path order.
    pub fn register(&self) -> Result<Vec<Registered>, BoxError> {
        if !self.database().is_file() {
            return Ok(Vec::new());
        }
        let database = VaultDatabase::open(self.sqlite.path(), Access::Look)?;
        database
            .registered()?
            .into_iter()
            .map(|base| {
                let holds_records = database.holdings(&base.id)?.holds_records;
                Ok(Registered {
                    path: base.location.path,
                    id: base.id.as_ref().to_owned(),
                    role: base.role,
                    holds_records,
                })
            })
            .collect()
    }
}

/// One row of the register.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Registered {
    pub path: String,
    pub id: String,
    pub role: BaseRole,
    pub holds_records: bool,
}

/// The structured result of a call that must succeed, with no warnings.
pub async fn ok(server: &ContextOsServer, name: &'static str, arguments: Value) -> Result<Value, BoxError> {
    let result = call(server, name, arguments).await?;
    let body = body(&result);
    assert_eq!(result.is_error, Some(false), "{name}: {body}");
    for field in ["warnings", "sidecar_warnings"] {
        if let Some(warnings) = body.get(field).and_then(Value::as_array) {
            assert!(warnings.is_empty(), "{name}: {body}");
        }
    }
    Ok(body)
}

/// The stable code of a call that must be refused.
pub async fn refused(server: &ContextOsServer, name: &'static str, arguments: Value) -> Result<String, BoxError> {
    let result = call(server, name, arguments).await?;
    let body = body(&result);
    assert_eq!(result.is_error, Some(true), "{name} was not refused: {body}");
    assert!(
        body["remediation"].as_str().is_some_and(|text| !text.is_empty()),
        "{name}: {result:?}"
    );
    Ok(body["code"].as_str().unwrap_or_default().to_owned())
}

fn body(result: &CallToolResult) -> Value {
    result.structured_content.clone().unwrap_or(Value::Null)
}

/// `base_record_create` arguments for a book in the reading base.
pub fn book(state: &str) -> Value {
    json!({"path": "memory/reading.base", "frontmatter": {"state": state, "pages": 10}, "content": "Body.\n"})
}

/// The note text of a book written by path.
pub fn note(id: &str, state: &str) -> String {
    format!("---\nid: {id}\nstate: {state}\n---\nBody of {id}.\n")
}
