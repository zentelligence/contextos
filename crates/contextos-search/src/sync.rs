//! Text-search synchronisation.
//!
//! `TextSearchService` keeps one vault root's text index aligned with its
//! markdown files. `update` applies `OperationEvent`s from the write pipeline
//! immediately, while `refresh` reconciles filesystem changes that bypassed
//! the pipeline entirely (external editors, synced files, or restored
//! backups) against the stored index state.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use contextos_core::{
    OpKind, OperationEvent, OperationWarning, PathError, UpdatesSearch, VaultPath, VaultPathInput, VaultRoot,
    VaultRootId, VaultSet,
};
use serde::Serialize;
use time::OffsetDateTime;

use crate::documents::{DocumentText, Documents, RecordSnapshot, SourceStamp};
use crate::text::{IndexEntry, IndexesText, TextBatch};
use crate::{DocumentSource, IndexedDocument, SearchError};

/// Construction input for one vault root's `TextSearchService`.
pub struct TextSyncConfig<I> {
    /// Identity of the vault root this service synchronises.
    pub root_id: VaultRootId,
    /// Resolved filesystem path of the vault root.
    pub root: PathBuf,
    /// Forward-slash relative path prefixes excluded from synchronisation.
    pub excludes: Vec<String>,
    /// The text index kept in sync.
    pub index: I,
}

/// Keeps one vault root's text index aligned with its markdown files.
///
/// `update` (an `UpdatesSearch` implementation) applies `OperationEvent`s from
/// the write pipeline immediately. `refresh` reconciles filesystem changes
/// made outside the pipeline against the stored index state.
pub struct TextSearchService<I> {
    root_id: VaultRootId,
    root: PathBuf,
    excludes: Vec<String>,
    index: I,
    documents: Documents,
}

impl<I> From<TextSyncConfig<I>> for TextSearchService<I> {
    fn from(value: TextSyncConfig<I>) -> Self {
        Self {
            documents: Documents::from(value.root.clone()),
            root_id: value.root_id,
            root: value.root,
            excludes: value.excludes,
            index: value.index,
        }
    }
}

impl<I> TextSearchService<I> {
    /// This service reading its documents through `documents`.
    pub(crate) fn reading(mut self, documents: Documents) -> Self {
        self.documents = documents;
        self
    }

    /// Returns the underlying text index.
    #[must_use]
    pub const fn index(&self) -> &I {
        &self.index
    }
}

/// Scan and reconciliation counts for one `refresh` pass.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct FreshnessReport {
    /// Markdown files successfully visited under the vault root.
    pub scanned: usize,
    /// Files upserted because they were missing or stale in the index.
    pub reindexed: usize,
    /// Stored entries removed because their file no longer exists.
    pub removed: usize,
}

impl<I: IndexesText> TextSearchService<I> {
    /// Reconciles the text index against the current filesystem state,
    /// detecting external changes that bypassed the write pipeline (external
    /// editors, synced files, or restored backups).
    ///
    /// Reads the vault without holding the index's writer lock, then commits through
    /// [`IndexesText::apply_checked`], which re-checks each file it is about to write while holding it (see
    /// [`Self::commit_refresh`]), so a refresh never puts back a document older than one another write indexed while
    /// it ran.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the index or vault root cannot be read,
    /// or when the index cannot be written.
    pub fn refresh(&self) -> Result<FreshnessReport, SearchError> {
        let plan = self.plan_refresh()?;
        self.commit_refresh(plan)
    }

    /// Works out what bringing the index up to date requires, reading the vault and the index without writing.
    fn plan_refresh(&self) -> Result<RefreshPlan, SearchError> {
        let mut stored: BTreeMap<String, IndexEntry> = self
            .index
            .entries()?
            .into_iter()
            .map(|entry| (entry.path.clone(), entry))
            .collect();

        let snapshot = self.documents.snapshot();
        let files = self.documents.markdown(&snapshot, &self.excludes)?;
        let roots = resolve_single_root_set(&self.root)?;

        let mut plan = RefreshPlan::default();
        for relative in files {
            let existing = stored.remove(&relative);

            let Some(stamp) = self.documents.stamp(&snapshot, &relative) else {
                continue;
            };
            let modified = OffsetDateTime::from(stamp.modified);
            // A record says what its text hashes to without being read; a file is judged by its modification time.
            let current = |entry: &IndexEntry| {
                entry.modified == modified
                    && snapshot
                        .record(&relative)
                        .is_none_or(|record| entry.content_hash == <&str>::from(&record.content_hash))
            };

            if existing.as_ref().is_some_and(current) {
                plan.report.scanned = plan.report.scanned.saturating_add(1);
                continue;
            }

            let Some((stamp, document)) = self.document(&roots, &snapshot, &relative) else {
                continue;
            };
            plan.report.scanned = plan.report.scanned.saturating_add(1);
            let hash: &str = document.content_hash().into();
            let unchanged = existing.is_some_and(|entry| entry.content_hash == hash);
            plan.upserts.push((stamp, document));
            if !unchanged {
                plan.report.reindexed = plan.report.reindexed.saturating_add(1);
            }
        }

        plan.removals = stored.into_keys().filter(|path| !snapshot.retains(path)).collect();
        plan.report.removed = plan.removals.len();
        Ok(plan)
    }

    /// The document at `relative` as it is indexed, with its stamp, or `None` when it cannot be read as UTF-8 text or
    /// its path is not valid in the vault.
    fn document(
        &self,
        roots: &VaultSet,
        snapshot: &RecordSnapshot,
        relative: &str,
    ) -> Option<(SourceStamp, IndexedDocument)> {
        let source = self.documents.read_listed(snapshot, relative).ok()??;
        let path = VaultPath::try_from(VaultPathInput { roots, raw: relative }).ok()?;
        Some((source.stamp, indexed(&path, &source)))
    }

    /// Stages the current content of a document found changed at a refresh's commit. One that cannot be read as text
    /// is left as it is in the index, exactly as the refresh's scan leaves one.
    fn stage_reread(&self, roots: &VaultSet, snapshot: &RecordSnapshot, relative: &str, batch: &mut TextBatch) {
        if let Some((_, document)) = self.document(roots, snapshot, relative) {
            batch.upserts.push(document);
        }
    }

    /// Commits `plan` in one write, re-checking each file it names while holding the index's writer lock: a document
    /// whose file has changed since it was read is read again, one whose file has gone is removed instead, and a
    /// removal whose file has reappeared indexes it instead. Every other writer of the index writes the file first and
    /// takes the lock to index it after, so whatever the lock holder finds on disk is at least as new as anything
    /// already indexed, and anything written later is indexed after this commit. Nothing is written for a plan with
    /// nothing to do.
    fn commit_refresh(&self, plan: RefreshPlan) -> Result<FreshnessReport, SearchError> {
        if plan.upserts.is_empty() && plan.removals.is_empty() {
            return Ok(plan.report);
        }
        let report = plan.report;
        let roots = resolve_single_root_set(&self.root)?;
        let mut plan = Some(plan);
        self.index.apply_checked(&mut || {
            let plan = plan.take().unwrap_or_default();
            // Asked again while the lock is held, so nothing it says is older than what is already indexed.
            let snapshot = self.documents.snapshot();
            let mut batch = TextBatch::default();
            for (stamp, document) in plan.upserts {
                let relative = document.path().to_owned();
                match self.documents.stamp(&snapshot, &relative) {
                    _ if snapshot.withholds(&relative) => {}
                    Some(current) if current == stamp => batch.upserts.push(document),
                    Some(_) => self.stage_reread(&roots, &snapshot, &relative, &mut batch),
                    None if snapshot.retains(&relative) => {}
                    None => batch.removals.push(relative),
                }
            }
            for relative in plan.removals {
                match self.documents.stamp(&snapshot, &relative) {
                    _ if snapshot.retains(&relative) => {}
                    Some(_) => self.stage_reread(&roots, &snapshot, &relative, &mut batch),
                    None => batch.removals.push(relative),
                }
            }
            Ok(batch)
        })?;
        Ok(report)
    }

    /// Removes the document stored for `path`, ignoring any scope filter.
    fn remove_path(&self, path: &VaultPath) -> Result<(), SearchError> {
        self.index.remove(&path.portable_relative())
    }

    /// Works out what indexing `path` from its current filesystem content requires: a document to index, a removal
    /// (the file is missing or no longer a regular file), or nothing (the path is out of scope).
    fn plan_sync(&self, path: &VaultPath) -> Result<PlannedSync, SearchError> {
        let relative = path.portable_relative();
        if !in_scope(&self.excludes, &relative) {
            return Ok(PlannedSync::Skip);
        }

        let Some(source) = self.documents.read(&relative)? else {
            return Ok(PlannedSync::Remove(relative));
        };
        Ok(PlannedSync::Index(Box::new(indexed(path, &source))))
    }

    /// Commits the documents gathered so far as one batch.
    fn flush(&self, pending: &mut Vec<IndexedDocument>) -> Result<(), SearchError> {
        if pending.is_empty() {
            return Ok(());
        }
        self.index.index(pending)?;
        pending.clear();
        Ok(())
    }

    /// Indexes each of the documents at `paths` as it is now, removing those that are gone, in one batch.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the index cannot be written, or a document cannot be read.
    pub(crate) fn sync_documents(&self, paths: &BTreeSet<String>) -> Result<(), SearchError> {
        let roots = resolve_single_root_set(&self.root)?;
        let mut batch = TextBatch::default();
        for relative in paths.iter().filter(|relative| in_scope(&self.excludes, relative)) {
            let Some(source) = self.documents.read(relative)? else {
                batch.removals.push(relative.clone());
                continue;
            };
            if let Ok(path) = VaultPath::try_from(VaultPathInput {
                roots: &roots,
                raw: relative,
            }) {
                batch.upserts.push(indexed(&path, &source));
            }
        }
        if batch.upserts.is_empty() && batch.removals.is_empty() {
            return Ok(());
        }
        let mut batch = Some(batch);
        self.index.apply_checked(&mut || Ok(batch.take().unwrap_or_default()))
    }

    /// Gathers `path`'s document for the next batch, or applies its removal now, after committing what precedes
    /// it so changes still take effect in the order they arrived.
    fn stage_sync(&self, pending: &mut Vec<IndexedDocument>, path: &VaultPath) -> Result<(), SearchError> {
        match self.plan_sync(path)? {
            PlannedSync::Index(document) => pending.push(*document),
            PlannedSync::Remove(relative) => {
                self.flush(pending)?;
                self.index.remove(&relative)?;
            }
            PlannedSync::Skip => {}
        }
        Ok(())
    }

    /// Removes `path` now, after committing what precedes it.
    fn stage_removal(&self, pending: &mut Vec<IndexedDocument>, path: &VaultPath) -> Result<(), SearchError> {
        self.flush(pending)?;
        self.remove_path(path)
    }

    /// Applies every event in order. A path that cannot be applied (an unreadable document, say) is remembered and
    /// the rest of the batch still goes ahead, so one bad file cannot leave everything behind it unindexed; the first
    /// such failure is what is returned.
    fn apply_events(&self, events: &[OperationEvent], pending: &mut Vec<IndexedDocument>) -> Result<(), SearchError> {
        let mut first_failure = None;
        let mut note = |outcome: Result<(), SearchError>| {
            if let Err(error) = outcome {
                first_failure.get_or_insert(error);
            }
        };
        for event in events {
            match event.kind {
                OpKind::Delete => {
                    for path in event.paths.iter().filter(|path| path.root_id() == self.root_id) {
                        note(self.stage_removal(pending, path));
                    }
                }
                OpKind::Move => {
                    for (from, to) in event.relocations() {
                        if from.root_id() == self.root_id {
                            note(self.stage_removal(pending, from));
                        }
                        if to.root_id() == self.root_id {
                            note(self.stage_sync(pending, to));
                        }
                    }
                }
                OpKind::Create | OpKind::Modify | OpKind::Restore => {
                    for path in event.paths.iter().filter(|path| path.root_id() == self.root_id) {
                        note(self.stage_sync(pending, path));
                    }
                }
            }
        }
        first_failure.map_or(Ok(()), Err)
    }
}

/// What one refresh found to do: the documents it read, each with the stamp its file had when read, and the stored
/// entries whose files it found missing.
#[derive(Default)]
struct RefreshPlan {
    upserts: Vec<(SourceStamp, IndexedDocument)>,
    removals: Vec<String>,
    report: FreshnessReport,
}

/// The document read as `source`, as the text index takes it.
fn indexed(path: &VaultPath, source: &DocumentText) -> IndexedDocument {
    IndexedDocument::from(DocumentSource {
        path,
        content: &source.content,
        modified: source.modified(),
    })
}

/// What bringing one path's index entry up to date requires.
enum PlannedSync {
    Index(Box<IndexedDocument>),
    Remove(String),
    Skip,
}

impl<I: IndexesText> UpdatesSearch for TextSearchService<I> {
    fn update(&self, event: &OperationEvent) -> Result<(), OperationWarning> {
        self.update_all(std::slice::from_ref(event))
    }

    fn update_all(&self, events: &[OperationEvent]) -> Result<(), OperationWarning> {
        self.apply_all(events).map_err(OperationWarning::from)
    }
}

impl<I: IndexesText> TextSearchService<I> {
    /// Applies `events` as [`UpdatesSearch::update_all`] does, returning the first failure typed, so a caller can tell
    /// a damaged index from any other failure before reporting it as a warning.
    ///
    /// # Errors
    ///
    /// Returns the first failure to read a document or write the index.
    pub(crate) fn apply_all(&self, events: &[OperationEvent]) -> Result<(), SearchError> {
        let mut pending = Vec::new();
        let applied = self.apply_events(events, &mut pending);
        // What was gathered before a failure is still committed, so a partial batch is not silently dropped.
        let flushed = self.flush(&mut pending);
        applied.and(flushed)
    }
}

/// Reports whether `relative` is an in-scope markdown path: it must end with
/// `.md` and must not fall under any configured exclude prefix.
fn in_scope(excludes: &[String], relative: &str) -> bool {
    is_markdown(relative) && !is_excluded(excludes, relative)
}

/// Reports whether `relative` names a markdown file by extension: this
/// crate's one definition of "markdown file" (case-insensitive `.md`),
/// reused by `contextos-mcp`'s MCP resources surface so that surface
/// never grows a second, potentially divergent definition.
#[must_use]
pub fn is_markdown(relative: &str) -> bool {
    Path::new(relative)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

/// Reports whether `relative` equals or falls under one of `excludes`, each a
/// forward-slash relative path prefix.
fn is_excluded(excludes: &[String], relative: &str) -> bool {
    excludes.iter().any(|prefix| {
        relative == prefix.as_str()
            || relative
                .strip_prefix(prefix.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Builds a single-root `VaultSet` from the already-resolved vault root, used
/// to construct throwaway `VaultPath`s for files discovered by the walk.
fn resolve_single_root_set(root: &Path) -> Result<VaultSet, SearchError> {
    let vault_root = VaultRoot::try_from(root.to_path_buf()).map_err(|source| root_error(root, source))?;
    VaultSet::try_from(vec![vault_root]).map_err(|source| root_error(root, source))
}

fn root_error(root: &Path, source: PathError) -> SearchError {
    SearchError::IndexDirectory {
        path: root.display().to_string(),
        source: std::io::Error::other(source),
    }
}

#[cfg(test)]
#[path = "sync_test.rs"]
mod tests;
