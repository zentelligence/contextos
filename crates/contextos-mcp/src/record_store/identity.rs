//! Which database is a base's own, and what a write does to keep it so: the database is created for a new base, takes
//! the base's present path as its owner, and is named in the base's sidecar.

use contextos_core::{Clock, Origin, VaultRootId, WriteMutation};
use contextos_fs::ReadTextRequest;
use contextos_obsidian::FrontmatterDocument;
use contextos_records::{DatabaseId, NewDatabase, Owner, RecordDatabase, SqliteRecords, mark_primary};
use serde_json::{Map, Value};

use super::VaultRecords;
use super::catalogue::Concern;
use super::database::{DatabaseOf, NewRecords};
use super::declaration::{COPY_ROLE, DATABASE_ID, DATABASE_ROLE, DeclaringVault, SqliteBase, sidecar_of};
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
        let has_notes = || self.has_notes(root, base);
        self.databases.with(
            DatabaseOf {
                base,
                state_directory: vault.state_directory,
                access: vault.access,
                id: id.as_ref(),
                held_by: &held_by,
                has_notes: &has_notes,
            },
            operation,
        )
    }

    /// As [`Self::with_database`], for a change: the database first takes the base's present path as its owner, which
    /// is how a renamed base is recorded, and its marker is made to say the same.
    pub(super) fn changing<T>(
        &self,
        root: VaultRootId,
        base: &SqliteBase,
        operation: impl FnOnce(Option<&mut SqliteRecords>) -> Result<T, RecordIssue>,
    ) -> Result<T, RecordIssue> {
        self.with_database(root, base, |mut records| {
            if let Some(records) = records.as_deref_mut() {
                records.claim(&Owner::from(base))?;
                // Only a primary is ever handed here, and one that lacks its marker gains it now.
                self.mark(root, base)?;
            }
            operation(records)
        })
    }

    /// Marks the database of `base` as its primary one.
    fn mark(&self, root: VaultRootId, base: &SqliteBase) -> Result<(), RecordIssue> {
        let (vault, _) = self.vault(root).ok_or_else(|| RecordIssue::UnreadableDeclaration {
            base: base.base.clone(),
        })?;
        let id = match &base.id {
            Some(id) => Some(id.clone()),
            None => self.adoptable(root, &base.base)?,
        };
        if let Some(id) = id {
            mark_primary(vault.state_directory, &id, &Owner::from(base))?;
        }
        Ok(())
    }

    /// The database a sidecar with no id may take: the one that records the base's path as its owner and that no
    /// other base's sidecar names. It is left by a crash between creating and stamping, or by an id removed by hand.
    ///
    /// # Errors
    ///
    /// Refuses to choose between two, and to answer while a database that a marker speaks for the base with cannot be
    /// used: nothing may then be made or taken in its place.
    pub(super) fn adoptable(&self, root: VaultRootId, base: &str) -> Result<Option<DatabaseId>, RecordIssue> {
        let (vault, _) = self
            .vault(root)
            .ok_or_else(|| RecordIssue::UnreadableDeclaration { base: base.to_owned() })?;
        let mut candidates = vault.databases_owned_by(base);
        let unusable = {
            let (vault, mut catalogue) = self.catalogue(root)?;
            catalogue.watch(base);
            catalogue.refresh(vault, Concern::Path(base));
            catalogue.unusable_speaking(vault, base)?.is_some()
        };
        if candidates.is_empty() && !unusable {
            return Ok(None);
        }
        // A base renamed since it was last written to still names this path in its database, and may not be known.
        let (vault, mut catalogue) = self.catalogue(root)?;
        catalogue.search_again();
        catalogue.refresh(vault, Concern::Every);
        if let Some(issue) = catalogue.unusable_speaking(vault, base)? {
            return Err(issue);
        }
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
            Some(id) if base.id.is_none() => self.stamp(
                vault,
                Stamp {
                    base,
                    id: &id,
                    copy: false,
                },
            ),
            _ => Ok(()),
        }
    }

    /// Names the database in the base's sidecar, marked or not as a copy, writing nothing when it already says so.
    pub(super) fn stamp(&self, vault: DeclaringVault<'_>, stamp: Stamp<'_>) -> Result<(), RecordIssue> {
        let Stamp { base, id, copy } = stamp;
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
        let id = Value::String(id.as_ref().to_owned());
        let role = if copy {
            Value::String(COPY_ROLE.to_owned())
        } else {
            Value::Null
        };
        let held = |key| document.frontmatter().get(key).unwrap_or(&Value::Null);
        if held(DATABASE_ID) == &id && held(DATABASE_ROLE) == &role {
            return Ok(());
        }
        document.merge_frontmatter(Map::from_iter([
            (DATABASE_ID.to_owned(), id),
            (DATABASE_ROLE.to_owned(), role),
        ]));
        let result = writer
            .write_file(&WriteMutation {
                path,
                content: String::try_from(&document)?.into(),
                expected_hash: Some(source.content_hash),
                force: false,
                origin: Origin::Internal(SIDECAR_STAMP.to_owned()),
            })
            .map_err(|_| failed())?;
        for warning in result.warnings {
            tracing::warn!(code = warning.code, "a sidecar stamp was written but not fully routed");
        }
        Ok(())
    }
}

/// The origin of the server's own writes to a sidecar, which set off no further work on the base.
pub(super) const SIDECAR_STAMP: &str = "record-database";

/// What a sidecar is to say of its base's database.
#[derive(Clone, Copy)]
pub(super) struct Stamp<'a> {
    pub(super) base: &'a SqliteBase,
    pub(super) id: &'a DatabaseId,
    /// Whether the database only copies the base's notes.
    pub(super) copy: bool,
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
