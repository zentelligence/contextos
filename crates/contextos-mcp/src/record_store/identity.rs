//! Which database is a base's own, and what a write does to keep it so: the database is created for a new base, takes
//! the base's present path as its owner, and is named in the base's sidecar.

use contextos_core::{Clock, Origin, VaultRootId, WriteMutation};
use contextos_fs::ReadTextRequest;
use contextos_obsidian::FrontmatterDocument;
use contextos_records::{DatabaseId, NewDatabase, Owner, RecordDatabase, SqliteRecords};
use serde_json::{Map, Value};

use super::VaultRecords;
use super::catalogue::Concern;
use super::database::{DatabaseOf, NewRecords};
use super::declaration::{DATABASE_ID, DeclaringVault, SqliteBase, sidecar_of};
use super::discovery::exists_exactly;
use super::error::RecordIssue;

impl VaultRecords {
    /// Runs `operation` on the base's database, or on `None` for a base that is new and has none yet. Nothing is
    /// created.
    pub(super) fn with_database<T>(
        &self,
        root: VaultRootId,
        base: &SqliteBase,
        operation: impl FnOnce(Option<&mut SqliteRecords>) -> Result<T, RecordIssue>,
    ) -> Result<T, RecordIssue> {
        let (vault, _) = self.vault(root).ok_or_else(|| RecordIssue::UnreadableDeclaration {
            base: base.base.clone(),
        })?;
        let id = match &base.id {
            Some(id) => Some(id.clone()),
            None => self.adoptable(root, &base.base)?,
        };
        let held_by = |owner: &str| id.as_ref().is_some_and(|id| holds(vault, owner, id));
        self.databases.with(
            DatabaseOf {
                base,
                state_directory: vault.state_directory,
                id: id.as_ref(),
                held_by: &held_by,
            },
            operation,
        )
    }

    /// As [`Self::with_database`], for a change: the database first takes the base's present path as its owner, which
    /// is how a renamed base is recorded.
    pub(super) fn changing<T>(
        &self,
        root: VaultRootId,
        base: &SqliteBase,
        operation: impl FnOnce(Option<&mut SqliteRecords>) -> Result<T, RecordIssue>,
    ) -> Result<T, RecordIssue> {
        self.with_database(root, base, |mut records| {
            if let Some(records) = records.as_deref_mut() {
                records.claim(&Owner::from(base))?;
            }
            operation(records)
        })
    }

    /// The database a sidecar with no id may take: the one that records the base's path as its owner and that no
    /// other base's sidecar names. It is left by a crash between creating and stamping, or by an id removed by hand.
    ///
    /// # Errors
    ///
    /// Refuses to choose between two.
    pub(super) fn adoptable(&self, root: VaultRootId, base: &str) -> Result<Option<DatabaseId>, RecordIssue> {
        let (vault, _) = self
            .vault(root)
            .ok_or_else(|| RecordIssue::UnreadableDeclaration { base: base.to_owned() })?;
        let mut candidates = vault.databases_owned_by(base);
        if candidates.is_empty() {
            return Ok(None);
        }
        // A base renamed since it was last written to still names this path in its database, and may not be known.
        let (vault, mut catalogue) = self.catalogue(root)?;
        catalogue.search_again();
        catalogue.refresh(vault, Concern::Every);
        candidates.retain(|id| {
            !catalogue
                .bases()
                .any(|(other, declared)| other != base && declared.id.as_ref() == Some(id))
        });
        if candidates.len() > 1 {
            return Err(RecordIssue::DatabaseAmbiguous { base: base.to_owned() });
        }
        Ok(candidates.pop())
    }

    /// Creates the database of a new base, records the base as its owner, and names it in the sidecar, leaving a base
    /// that has all three as it is. The caller holds the vault's write lock.
    pub(super) fn ready(&self, root: VaultRootId, base: &SqliteBase) -> Result<(), RecordIssue> {
        let failed = || RecordIssue::Stamp {
            base: base.base.clone(),
        };
        let (vault, _) = self.vault(root).ok_or_else(failed)?;
        // Refuses what cannot be served before anything is made.
        let new = self.with_database(root, base, |records| Ok(records.is_none()))?;
        let id = match &base.id {
            Some(id) => Some(id.clone()),
            None if new => {
                let id = DatabaseId::from(NewDatabase {
                    base: &base.base,
                    at: self.clock.now(),
                });
                SqliteRecords::create(RecordDatabase::from(NewRecords {
                    base,
                    state_directory: vault.state_directory,
                    id: id.clone(),
                }))?;
                Some(id)
            }
            None => self.adoptable(root, &base.base)?,
        };
        self.changing(root, base, |_| Ok(()))?;
        match id {
            Some(id) if base.id.is_none() => self.stamp(vault, base, &id),
            _ => Ok(()),
        }
    }

    fn stamp(&self, vault: DeclaringVault<'_>, base: &SqliteBase, id: &DatabaseId) -> Result<(), RecordIssue> {
        let failed = || RecordIssue::Stamp {
            base: base.base.clone(),
        };
        let writer = self
            .writer
            .get()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(failed)?;
        let path = vault.path(&sidecar_of(&base.base)).ok_or_else(failed)?;
        let source = self
            .files
            .read_text(&ReadTextRequest {
                path: path.clone(),
                limit: None,
            })
            .map_err(|_| failed())?;
        let mut document = FrontmatterDocument::try_from(source.content.as_str())?;
        if document.frontmatter().contains_key(DATABASE_ID) {
            return Ok(());
        }
        let stamp = Value::String(id.as_ref().to_owned());
        document.merge_frontmatter(Map::from_iter([(DATABASE_ID.to_owned(), stamp)]));
        let result = writer
            .write_file(&WriteMutation {
                path,
                content: String::try_from(&document)?.into(),
                expected_hash: Some(source.content_hash),
                force: false,
                origin: Origin::Internal("record-database".to_owned()),
            })
            .map_err(|_| failed())?;
        for warning in result.warnings {
            tracing::warn!(code = warning.code, "a sidecar stamp was written but not fully routed");
        }
        Ok(())
    }
}

/// Whether there is still a base at `base` whose sidecar names the database `id`. A sidecar that cannot be read may
/// name it, so it is taken to.
pub(super) fn holds(vault: DeclaringVault<'_>, base: &str, id: &DatabaseId) -> bool {
    exists_exactly(vault.root.path(), base)
        && vault.sidecar_facts(&sidecar_of(base)).is_some_and(|facts| match facts {
            super::declaration::SidecarFacts::Unreadable { .. } => true,
            read @ super::declaration::SidecarFacts::Read { .. } => read.id() == Some(id),
        })
}
