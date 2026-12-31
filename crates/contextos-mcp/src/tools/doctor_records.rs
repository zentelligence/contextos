//! What `doctor_resolve` does when its `path` names a base: rebuild that base's lost records from its notes,
//! or say why not. Naming the base is the operator's approval, so such a call does nothing else, and no other call
//! rebuilds anything.

use std::path::Path;
use std::sync::Arc;

use contextos_core::{
    Clock, OpKind, OperationEvent, OperationWarning, Origin, RoutesOperations, UpdatesSearch, VaultPath, VaultRootId,
    VaultSet,
};
use contextos_search::VaultSearchService;

use super::doctor::{DoctorResolveOutcome, DoctorResolveToolResult, DoctorToolResult};
use crate::Config;
use crate::doctor::record_databases::{LOSSES, STALE_NOTES, inspector};
use crate::doctor::{DoctorCheck, DoctorError, DoctorReport, LinkSources};
use crate::doctor_kind::DoctorKind;
use crate::projection_wiring::Projection;
use crate::record_store::{Loss, Others, RebuildRefusal, Rebuilt, VaultRecords, only_looking};
use crate::server_clock::ServerClock;

/// The `.base` file a `path` argument names.
pub(super) struct NamedBase(VaultPath);

impl NamedBase {
    /// The base `target` names, or `None` when it names a vault, a folder, or any other file.
    pub(super) fn within(target: Option<VaultPath>) -> Option<Self> {
        target
            .filter(|path| {
                Path::new(&path.portable_relative())
                    .extension()
                    .is_some_and(|extension| extension == "base")
            })
            .map(Self)
    }
}

/// What a rebuild works through.
pub(super) struct RebuildContext<'a> {
    pub(super) config: &'a Config,
    pub(super) roots: &'a VaultSet,
    /// The server's own record store, so that it forgets what it held against the lost database.
    pub(super) records: &'a VaultRecords,
    pub(super) search: &'a [Option<Arc<VaultSearchService>>],
    pub(super) projection: &'a Projection,
    pub(super) router: &'a dyn RoutesOperations,
}

/// One outcome about the named base.
fn outcome(
    roots: &VaultSet,
    root: VaultRootId,
    kind: DoctorKind,
    resolved: bool,
    message: String,
) -> DoctorResolveOutcome {
    let vault = usize::try_from(root).ok().and_then(|index| roots.iter().nth(index));
    DoctorResolveOutcome {
        subject: kind.to_string(),
        kind,
        vault_path: vault.map(|vault| vault.path().display().to_string()),
        vault_name: vault.map(|vault| vault.name().to_owned()),
        resolved,
        message,
    }
}

const fn kind_of(loss: Loss) -> DoctorKind {
    match loss {
        Loss::Missing | Loss::Absent => DoctorKind::RecordDatabaseMissing,
        Loss::Damaged => DoctorKind::RecordDatabaseDamaged,
    }
}

/// What a rebuild of a damaged database does with the other bases it holds, in the words of `carried` and `left`.
fn others_of(others: &Others, carried: &str, left: &str) -> String {
    if others.register_unreadable {
        return format!("; the damaged database cannot say which bases it held, so no other base {carried}");
    }
    let mut told = String::new();
    for (paths, what) in [(&others.carried, carried), (&others.left, left)] {
        if !paths.is_empty() {
            told.push_str("; ");
            told.push_str(what);
            told.push_str(": ");
            told.push_str(&paths.join(", "));
        }
    }
    told
}

fn refusal(roots: &VaultSet, root: VaultRootId, refused: &RebuildRefusal) -> DoctorResolveOutcome {
    let message = format!("nothing was rebuilt: {refused} ({})", refused.code());
    outcome(roots, root, DoctorKind::RecordDatabases, false, message)
}

/// What [`rebuild`] would do, from the configuration alone, writing nothing.
pub(super) fn preview(
    config: &Config,
    roots: &VaultSet,
    base: &NamedBase,
) -> Result<DoctorResolveToolResult, DoctorError> {
    let report = DoctorReport::assess(config, None, None, LinkSources::Skip)?;
    let filesystem = crate::doctor::filesystem_for(config, roots)?;
    let records = inspector(config, roots, &filesystem)?;
    let root = base.0.root_id();
    let relative = base.0.portable_relative();
    // Judging the database opens it, which must leave a journal to be played back where it is.
    let planned = match only_looking(|| records.rebuildable(root, &relative)) {
        Ok(plan) => {
            let others = others_of(
                &plan.others,
                "would be carried across as it was",
                "cannot be carried, and would be left refused",
            );
            let message = match plan.notes {
                None => format!(
                    "would rebuild the database, carrying the records of {relative} across as they are, since they \
                     can all still be read, and reading no note; whatever is damaged is kept{others}"
                ),
                Some(notes) => {
                    let stale = if plan.writes_notes {
                        String::new()
                    } else {
                        format!("; {STALE_NOTES}")
                    };
                    format!(
                        "would rebuild the records of {relative} from {notes} notes, keeping whatever is damaged; \
                         {LOSSES}{stale}{others}"
                    )
                }
            };
            outcome(roots, root, kind_of(plan.loss), false, message)
        }
        Err(refused) => refusal(roots, root, &refused),
    };
    Ok(DoctorResolveToolResult {
        outcomes: vec![planned],
        report: DoctorToolResult::from(report),
    })
}

/// Rebuilds the named base's database. The caller holds the vault's write lock, which `release` gives up once the
/// database is in place.
pub(super) fn rebuild(
    context: &RebuildContext<'_>,
    base: &NamedBase,
    release: impl FnOnce(),
) -> DoctorResolveToolResult {
    let root = base.0.root_id();
    let relative = base.0.portable_relative();
    let rebuilt = context.records.rebuild(root, &relative);
    // Logged before the lock is given up, as every other change is: a rebuild can lose records, so the vault keeps an
    // account of when it was done.
    let logged = rebuilt.as_ref().map_or_else(
        |_| Vec::new(),
        |rebuilt| {
            context.router.route(&OperationEvent {
                kind: OpKind::Modify,
                paths: vec![base.0.clone()],
                origin: Origin::Tool("doctor_resolve".to_owned()),
                summary: if rebuilt.carried {
                    "Rebuilt a record database, carrying its records across".to_owned()
                } else {
                    format!("Rebuilt a record database from {} notes", rebuilt.records.len())
                },
                at: ServerClock::default().now(),
            })
        },
    );
    release();
    let done = match rebuilt {
        Ok(rebuilt) => done(context, root, &relative, rebuilt, &logged),
        Err(refused) => refusal(context.roots, root, &refused),
    };
    let assessed = DoctorReport::assess(
        context.config,
        None,
        Some(context.projection),
        LinkSources::Live(context.search),
    );
    let mut outcomes = vec![done];
    let report = match assessed {
        Ok(report) => report,
        Err(error) => unassessed(&mut outcomes, &error),
    };
    DoctorResolveToolResult {
        outcomes,
        report: DoctorToolResult::from(report),
    }
}

/// Stands in for the report that closes a resolution when it cannot be made. The work is done by then, so each outcome
/// keeps what it says and gains a warning, and the report says only that there is none.
pub(super) fn unassessed(outcomes: &mut [DoctorResolveOutcome], error: &DoctorError) -> DoctorReport {
    let warning = format!("the closing doctor report could not be made: {error}");
    for outcome in outcomes {
        outcome.message.push_str("; warning: ");
        outcome.message.push_str(&warning);
    }
    DoctorReport {
        checks: vec![DoctorCheck::fail(
            DoctorKind::Configuration,
            warning,
            "Correct the configuration, and run doctor again.",
        )],
    }
}

/// The outcome of a rebuild that was made, with what routing it warned of, having told search what the records now
/// hold.
fn done(
    context: &RebuildContext<'_>,
    root: VaultRootId,
    relative: &str,
    rebuilt: Rebuilt,
    logged: &[OperationWarning],
) -> DoctorResolveOutcome {
    let mut message = if rebuilt.carried {
        format!("rebuilt the database, carrying the records of {relative} across as they were")
    } else {
        format!(
            "rebuilt the records of {relative} from {} notes; {LOSSES}",
            rebuilt.records.len()
        )
    };
    message.push_str(&others_of(
        &rebuilt.others,
        "was carried across as it was",
        "could not be carried, and is left refused",
    ));
    for (index, kept) in rebuilt.kept.iter().enumerate() {
        let lead = if index == 0 {
            "; what was in its place is kept at "
        } else {
            ", "
        };
        message.push_str(lead);
        message.push_str(&kept.display().to_string());
    }
    let service = usize::try_from(root)
        .ok()
        .and_then(|index| context.search.get(index)?.clone());
    // No record's file changed, so only search, which reads each record, has anything to catch up on.
    let updated = service.map_or(Ok(()), |service| {
        service.update(&OperationEvent {
            kind: OpKind::Modify,
            paths: rebuilt.records,
            origin: Origin::Internal("record-rebuild".to_owned()),
            summary: "Rebuilt a record database".to_owned(),
            at: ServerClock::default().now(),
        })
    });
    if let Err(warning) = updated {
        message.push_str("; search is not yet up to date: ");
        message.push_str(&warning.code);
    }
    if let Some(code) = rebuilt.unstamped {
        message.push_str("; the sidecar could not be given the base's id: ");
        message.push_str(code);
    }
    for warning in logged {
        message.push_str("; warning: ");
        message.push_str(&warning.code);
    }
    outcome(context.roots, root, kind_of(rebuilt.loss), true, message)
}
