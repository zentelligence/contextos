//! The step between a completed mutation and the services that follow it: generated notes are brought into line
//! first, so that the index and Git see them as part of the same change.

use std::sync::Arc;

use contextos_core::{OpKind, OperationEvent, OperationWarning, Origin, RoutesOperations, VaultPath};

use super::VaultRecords;
use super::notes::NotesOutcome;
use crate::server::SubstrateRouter;

/// The router of the write pipeline tools mutate through.
#[derive(Clone, Debug)]
pub(crate) struct NoteRouter {
    pub(crate) records: Arc<VaultRecords>,
    pub(crate) services: SubstrateRouter,
}

/// Whether the event already covers `path`, so that the services follow it without being told again.
fn covered(event: &OperationEvent, path: &VaultPath) -> bool {
    event
        .paths
        .iter()
        .any(|named| path.root_id() == named.root_id() && path.relative().starts_with(named.relative()))
}

impl RoutesOperations for NoteRouter {
    fn route(&self, event: &OperationEvent) -> Vec<OperationWarning> {
        let NotesOutcome { mut warnings, changed } = self.records.notes_after(event);
        warnings.extend(self.services.route(event));
        let others: Vec<VaultPath> = changed.into_iter().filter(|path| !covered(event, path)).collect();
        if !others.is_empty() {
            warnings.extend(self.services.route(&OperationEvent {
                kind: OpKind::Modify,
                paths: others,
                origin: Origin::Internal("record-notes".to_owned()),
                summary: "Brought generated notes into line with their records".to_owned(),
                at: event.at,
            }));
        }
        warnings
    }
}

impl NoteRouter {
    /// Finishes the notes an earlier run left to do, and hands what changed to the services that follow a write.
    pub(crate) fn finish_notes(&self, at: time::OffsetDateTime) {
        let paths = self.records.finish_notes();
        if paths.is_empty() {
            return;
        }
        let warnings = self.services.route(&OperationEvent {
            kind: OpKind::Modify,
            paths,
            origin: Origin::Internal("record-notes".to_owned()),
            summary: "Finished generated notes left to do".to_owned(),
            at,
        });
        for warning in warnings {
            tracing::warn!(code = %warning.code, "a generated note was written but not fully routed");
        }
    }
}
