//! What a rebuild keeps of the notes its scan could not read: records whose store cannot be read at present, which a
//! rebuild must not take for deleted.

use petgraph::Direction;

use super::mutate::NoteFacts;
use super::{EdgeLink, GraphNodeKind, LinkGraph, NoteStamp, PendingChanges, VaultScan};

/// One note as the graph already holds it.
pub(super) struct KeptNote {
    pub(super) path: String,
    pub(super) title: String,
    unreadable: Option<String>,
    base: Option<String>,
    stamp: Option<NoteStamp>,
    links: Vec<EdgeLink>,
}

impl KeptNote {
    pub(super) fn facts(&self) -> NoteFacts<'_> {
        NoteFacts {
            unreadable: self.unreadable.as_deref(),
            base: self.base.as_deref(),
            stamp: self.stamp,
        }
    }
}

impl LinkGraph {
    /// The notes held that `scan` could not read, with their links as written.
    pub(super) fn unread_notes(&mut self, scan: &VaultScan) -> Vec<KeptNote> {
        if scan.unread_records.is_empty() {
            return Vec::new();
        }
        // A graph that cannot be read holds nothing to keep, and the rebuild under way replaces it.
        if let Err(error) = self.catch_up() {
            tracing::warn!(
                code = error.code(),
                "the link graph could not be read before its rebuild"
            );
        }
        let scanned: std::collections::BTreeSet<&str> = scan
            .notes
            .iter()
            .map(|(path, ..)| path.as_str())
            .chain(scan.unreadable.iter().map(|note| note.path.as_str()))
            .collect();
        self.index
            .iter()
            .filter(|(path, _)| {
                !scanned.contains(path.as_str()) && scan.unread_records.iter().any(|area| area.may_hold(path))
            })
            .filter_map(|(_, &idx)| {
                let node = self.graph.node_weight(idx)?;
                (node.kind == GraphNodeKind::Note).then(|| KeptNote {
                    path: node.path.clone(),
                    title: node.title.clone(),
                    unreadable: node.unreadable.clone(),
                    base: node.base.clone(),
                    stamp: node.stamp,
                    links: self
                        .graph
                        .edges_directed(idx, Direction::Outgoing)
                        .map(|edge| edge.weight().link.clone())
                        .collect(),
                })
            })
            .collect()
    }

    /// Resolves a kept note's links again.
    pub(super) fn wire_kept(&mut self, note: KeptNote, changes: &mut PendingChanges) {
        if let Some(&node_idx) = self.index.get(note.path.as_str()) {
            for link in note.links {
                self.wire_link(node_idx, link, changes);
            }
        }
    }
}
