//! The documents a removed or moved folder carried. An event names the folder alone, and the text index and the
//! embedding queue work a document at a time, so they are told which documents those were and are.

use std::collections::BTreeSet;

use contextos_core::{OpKind, OperationEvent};

use crate::{IndexesText, SearchError, StoresVectors};

use super::VaultSearchService;
use super::scan::is_markdown;

impl VaultSearchService {
    /// Every document below a folder that `events` removed or moved: those the indexes hold there, and those now at
    /// where it was moved to. Ask before the events are applied.
    pub(super) fn carried_documents(&self, events: &[OperationEvent]) -> Result<BTreeSet<String>, SearchError> {
        let mut gone = Vec::new();
        let mut arrived = Vec::new();
        for event in events {
            let (from, to): (Vec<_>, Vec<_>) = match event.kind {
                OpKind::Delete => (event.paths.iter().collect(), Vec::new()),
                OpKind::Move => event.relocations().unzip(),
                OpKind::Create | OpKind::Modify | OpKind::Restore => continue,
            };
            let folder_like = |paths: Vec<&contextos_core::VaultPath>| {
                paths
                    .into_iter()
                    .filter(|path| path.root_id() == self.root_id)
                    .map(contextos_core::VaultPath::portable_relative)
                    .filter(|relative| !relative.is_empty() && !is_markdown(relative))
                    .collect::<Vec<_>>()
            };
            gone.extend(folder_like(from));
            arrived.extend(folder_like(to));
        }
        let mut carried = BTreeSet::new();
        if !gone.is_empty() {
            let prefixes: Vec<String> = gone.iter().map(|folder| format!("{folder}/")).collect();
            carried.extend(
                self.indexed_paths()?
                    .into_iter()
                    .filter(|path| prefixes.iter().any(|prefix| path.starts_with(prefix))),
            );
        }
        if !arrived.is_empty() {
            let snapshot = self.documents.snapshot();
            for folder in arrived {
                carried.extend(self.documents.markdown_below(&snapshot, &self.excludes, &folder)?);
            }
        }
        Ok(carried)
    }

    /// Every path the text index or the vector store holds.
    fn indexed_paths(&self) -> Result<BTreeSet<String>, SearchError> {
        let mut paths = BTreeSet::new();
        if let Some(slot) = &self.text {
            paths.extend(slot.get()?.index().entries()?.into_iter().map(|entry| entry.path));
        }
        if let Some(semantic) = &self.semantic {
            paths.extend(semantic.store().paths()?);
        }
        Ok(paths)
    }
}
