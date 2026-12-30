//! Keeping the register and each base's sidecar saying the same: a base is registered when it is new, takes its
//! present path in the register at the next write after a rename, and is named in its sidecar.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use contextos_core::{Clock, Origin, VaultRootId, WriteMutation};
use contextos_fs::ReadTextRequest;
use contextos_obsidian::FrontmatterDocument;
use contextos_records::{
    BaseId, BaseLocation, BaseRecords, BaseRole, NewBase, NewBaseId, RecordsError, RegisteredBase, VaultDatabase,
    database_file,
};
use serde_json::{Map, Value};

use super::catalogue::Concern;
use super::declaration::{BASE_ID, DeclaringVault, SidecarFacts, SqliteBase, sidecar_of};
use super::discovery::{Search, exists_exactly, search};
use super::error::{RecordIssue, Unfit};
use super::folder::asking;
use super::ownership::Unusable;
use super::{VaultRecords, access};

/// Where the bases that hold a row are, by the id of each row held.
pub(super) type Holders = BTreeMap<String, BaseLocation>;

impl VaultRecords {
    /// Runs `operation` on the records of a base whose primary store the database is, or on `None` for a base that is
    /// new and has none yet. Nothing is created.
    ///
    /// # Errors
    ///
    /// Refuses a base whose records are still its notes, and otherwise returns the database's or the operation's
    /// failure.
    pub(super) fn with_database<T>(
        &self,
        root: VaultRootId,
        base: &SqliteBase,
        operation: impl FnOnce(Option<&mut BaseRecords<'_>>) -> Result<T, RecordIssue>,
    ) -> Result<T, RecordIssue> {
        let Some(row) = self.registered_row(root, base)? else {
            return operation(None);
        };
        asking(base);
        self.database(root, &base.base)?
            .with(access(), |database| {
                let Some((database, _)) = database else {
                    return Err(RecordsError::Missing.into());
                };
                operation(Some(&mut database.records_of(&row.id, &base.columns)?))
            })
            .map_err(|issue| issue.about(&base.base))
    }

    /// Whether the row with `id` holds records, taken to when it cannot be told, so that nothing is removed or given
    /// away on the strength of a failure.
    pub(super) fn holds_records(&self, root: VaultRootId, id: &BaseId) -> bool {
        self.database(root, id.as_ref())
            .and_then(|database| {
                database.with(access(), |database| {
                    Ok(database.map(|(database, _)| database.holdings(id)).transpose()?)
                })
            })
            .unwrap_or_else(|issue| {
                tracing::warn!(code = issue.code(), "what a base holds could not be told");
                None
            })
            .is_none_or(|held| held.holds_records)
    }

    /// The row the records of `base` are read from, or `None` for a base that has none yet and no note to take.
    ///
    /// # Errors
    ///
    /// Returns [`RecordIssue::ImportIncomplete`] while the base's records are still its notes.
    pub(super) fn registered_row<'a>(
        &self,
        root: VaultRootId,
        base: &'a SqliteBase,
    ) -> Result<Option<&'a RegisteredBase>, RecordIssue> {
        let unpromoted = || RecordIssue::ImportIncomplete {
            base: base.base.clone(),
            unfit: Unfit::default(),
        };
        let Some(row) = &base.row else {
            return if base.assigned || self.has_notes(root, base) {
                Err(unpromoted())
            } else {
                Ok(None)
            };
        };
        if row.role == BaseRole::Copy {
            return Err(unpromoted());
        }
        Ok(Some(row))
    }

    /// As [`Self::with_database`], for a change: the register first takes the base's present path, and the sidecar
    /// the id of a base that has taken up the records registered there.
    pub(super) fn changing<T>(
        &self,
        root: VaultRootId,
        base: &SqliteBase,
        operation: impl FnOnce(Option<&mut BaseRecords<'_>>) -> Result<T, RecordIssue>,
    ) -> Result<T, RecordIssue> {
        if base.row.as_ref().is_some_and(|row| row.role == BaseRole::Primary) {
            self.claim(root, base)?;
            self.name_in_sidecar(root, base)?;
        }
        self.with_database(root, base, operation)
    }

    /// Records the base's present path and folder in its row.
    pub(super) fn claim(&self, root: VaultRootId, base: &SqliteBase) -> Result<(), RecordIssue> {
        let Some(row) = &base.row else {
            return Ok(());
        };
        let location = BaseLocation::from(&*base.definition);
        if row.location == location {
            return Ok(());
        }
        self.relocate(root, &row.id, &location)
            .map_err(|issue| issue.about(&base.base))
    }

    /// Records `location` as that of the row `id`.
    pub(super) fn relocate(&self, root: VaultRootId, id: &BaseId, location: &BaseLocation) -> Result<(), RecordIssue> {
        let holders = self.holders(root)?;
        self.database(root, &location.path)?.with(access(), |database| {
            let Some((database, _)) = database else {
                return Err(RecordsError::Missing.into());
            };
            make_room(database, &location.path, id, &holders)?;
            Ok(database.relocate(id, location)?)
        })
    }

    /// Where each base that holds a row is now.
    pub(super) fn holders(&self, root: VaultRootId) -> Result<Holders, RecordIssue> {
        let (_, catalogue) = self.refreshed(root, Concern::Every)?;
        Ok(catalogue
            .bases()
            .filter(|(_, declared)| !declared.copy)
            .filter_map(|(path, declared)| {
                let row = declared.row.as_ref()?;
                let folder = declared.folder.clone()?;
                Some((
                    row.id.as_ref().to_owned(),
                    BaseLocation {
                        path: path.to_owned(),
                        folder: folder.path,
                        includes_subfolders: folder.includes_subfolders,
                    },
                ))
            })
            .collect())
    }

    /// The base with a row of its own, registered in `role` when it has none. The caller holds the vault's write lock.
    ///
    /// # Errors
    ///
    /// Refuses to make a database where one is lost, and returns why the base could not be registered.
    pub(super) fn registered(
        &self,
        root: VaultRootId,
        base: &SqliteBase,
        role: BaseRole,
    ) -> Result<Arc<SqliteBase>, RecordIssue> {
        if base.row.is_some() {
            return Ok(Arc::new(base.clone()));
        }
        self.refuse_lost(root, &base.base)?;
        let database = self.database(root, &base.base)?;
        database.create().map_err(|issue| issue.about(&base.base))?;
        let id = base.id.clone().unwrap_or_else(|| {
            BaseId::from(NewBaseId {
                base: &base.base,
                at: self.clock.now(),
            })
        });
        let location = BaseLocation::from(&*base.definition);
        let holders = self.holders(root)?;
        let row = database
            .with(access(), |database| {
                let Some((database, _)) = database else {
                    return Err(RecordsError::Missing.into());
                };
                make_room(database, &location.path, &id, &holders)?;
                database.register(NewBase {
                    id: &id,
                    location: &location,
                    role,
                    columns: &base.columns,
                })?;
                let summary = database.base_with_id(&id)?;
                Ok(summary
                    .ok_or_else(|| RecordsError::BaseMissing { base_id: id.clone() })?
                    .base)
            })
            .map_err(|issue| issue.about(&base.base))?;
        Ok(Arc::new(SqliteBase {
            definition: Arc::clone(&base.definition),
            row: Some(row),
        }))
    }

    /// Refuses to make a database for `base` when one is absent though some base of the vault had its records in it.
    /// Every sidecar is read again here, since nothing read earlier may stand for what is there now.
    pub(super) fn refuse_lost(&self, root: VaultRootId, base: &str) -> Result<(), RecordIssue> {
        let exists = self
            .database(root, base)?
            .directory()
            .map(|directory| database_file(directory).try_exists())
            .transpose()
            .map_err(|source| RecordIssue::from(RecordsError::Folder { source }).about(base))?;
        if exists == Some(true) {
            return Ok(());
        }
        let Some((vault, _)) = self.vault(root) else {
            return Ok(());
        };
        match had_records(vault) {
            Ok(false) => Ok(()),
            Ok(true) => Err(Unusable::Database(RecordsError::Missing).refusing(base)),
            Err(unsearched) => Err(RecordIssue::Unsearched {
                base: base.to_owned(),
                unsearched,
            }),
        }
    }

    /// Makes a base ready to take a record: registered, at its present path, and named in its sidecar. The caller
    /// holds the vault's write lock.
    pub(super) fn ready(&self, root: VaultRootId, base: &SqliteBase) -> Result<Arc<SqliteBase>, RecordIssue> {
        // Refuses what cannot be served before anything is made.
        self.with_database(root, base, |_| Ok(()))?;
        let base = self.registered(root, base, BaseRole::Primary)?;
        self.claim(root, &base)?;
        self.name_in_sidecar(root, &base)?;
        Ok(base)
    }

    /// Writes the id of the base's row in its sidecar, when the sidecar does not hold it.
    pub(super) fn name_in_sidecar(&self, root: VaultRootId, base: &SqliteBase) -> Result<(), RecordIssue> {
        let Some(row) = base.row.as_ref().filter(|row| base.id.as_ref() != Some(&row.id)) else {
            return Ok(());
        };
        self.stamp(root, &base.base, &row.id)
    }

    /// Writes `id` in the sidecar of the base at `base`, writing nothing when it already holds it.
    pub(super) fn stamp(&self, root: VaultRootId, base: &str, id: &BaseId) -> Result<(), RecordIssue> {
        let failed = || RecordIssue::Stamp { base: base.to_owned() };
        let (vault, _) = self.vault(root).ok_or_else(failed)?;
        let writer = self
            .writer
            .get()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(failed)?;
        let path = vault.path(&sidecar_of(base)).ok_or_else(failed)?;
        let source = self
            .files
            .read_text(&ReadTextRequest {
                path: path.clone(),
                limit: None,
            })
            .map_err(|_| failed())?;
        let mut document = FrontmatterDocument::try_from(source.content.as_str())?;
        let id = Value::String(id.as_ref().to_owned());
        if document.frontmatter().get(BASE_ID) == Some(&id) {
            return Ok(());
        }
        document.merge_frontmatter(Map::from_iter([(BASE_ID.to_owned(), id)]));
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

/// Leaves the path `path` free for the row `id`. A row already there belongs to a base renamed from it, which is
/// recorded where it is now; one no base holds is set aside under a name no file has, keeping its records and keys.
pub(super) fn make_room(
    database: &mut VaultDatabase,
    path: &str,
    id: &BaseId,
    holders: &Holders,
) -> Result<(), RecordsError> {
    let Some(held) = database.base_at(path)?.filter(|held| held.base.id != *id) else {
        return Ok(());
    };
    match database.relocate(&held.base.id, &vacated(path, &held.base, holders)) {
        // Another row is where the base is now, which its next write settles.
        Err(RecordsError::Registered { .. }) => database.relocate(&held.base.id, &aside(path, &held.base)),
        relocated => relocated,
    }
}

/// Where the row `held` goes when it has to leave the path `path` to another.
pub(super) fn vacated(path: &str, held: &RegisteredBase, holders: &Holders) -> BaseLocation {
    holders
        .get(held.id.as_ref())
        .filter(|location| location.path != path)
        .cloned()
        .unwrap_or_else(|| aside(path, held))
}

/// The name no file has under which the row `held`, which no base holds, keeps its records.
fn aside(path: &str, held: &RegisteredBase) -> BaseLocation {
    BaseLocation {
        path: format!("{path}#{}", held.id.as_ref()),
        ..held.location.clone()
    }
}

/// Whether any sidecar of the vault says that a database held its base's records.
///
/// # Errors
///
/// Returns the folder or file that could not be looked at, when none that could says so.
pub(super) fn had_records(vault: DeclaringVault<'_>) -> Result<bool, String> {
    let root = vault.root.path();
    let Search { files, mut unsearched } = search(root);
    for file in files {
        let path = Path::new(&file);
        let sidecar = match path.extension().and_then(std::ffi::OsStr::to_str) {
            Some("base") => sidecar_of(&file),
            Some("md") if !root.join(path).with_extension("base").is_file() => file,
            _ => continue,
        };
        let Some(facts) = vault.sidecar_facts(&sidecar) else {
            continue;
        };
        if facts.is_sqlite() && (facts.names_a_base() || matches!(facts, SidecarFacts::Unreadable { .. })) {
            return Ok(true);
        }
        // One that cannot be opened may say so.
        if matches!(facts, SidecarFacts::Unreadable { .. }) && vault.text(&sidecar).is_none() {
            unsearched.get_or_insert(sidecar);
        }
    }
    unsearched.map_or(Ok(false), Err)
}

/// Whether there is still a base at `base` whose sidecar holds `id`. A sidecar that cannot be read may hold it, so it
/// is taken to.
pub(super) fn holds(vault: DeclaringVault<'_>, base: &str, id: &BaseId) -> bool {
    exists_exactly(vault.root.path(), base)
        && vault.sidecar_facts(&sidecar_of(base)).is_some_and(|facts| match facts {
            SidecarFacts::Unreadable { .. } => true,
            read @ SidecarFacts::Read { .. } => read.id() == Some(id),
        })
}

#[cfg(test)]
#[path = "identity_test.rs"]
mod tests;
