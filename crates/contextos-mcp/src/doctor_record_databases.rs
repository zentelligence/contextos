//! The doctor's record database checks: whether the database of each base that keeps records in SQLite can be read and
//! is that base's own. Looking changes nothing. A vault with no such base and no record database gets none of these
//! checks.
//!
//! None is ever auto-fixable. The one `doctor_resolve` can act on, a primary database that is missing or damaged, needs
//! the operator's approval, which naming the base in its `path` gives.

use std::fmt::Write as _;

use contextos_core::{LocalClockInput, OperatorTimeZone, VaultRootId, VaultSet};
use contextos_fs::Filesystem;
use contextos_records::{DatabaseCondition, DatabaseRole};

use crate::doctor::{DoctorCheck, DoctorError};
use crate::doctor_kind::DoctorKind;
use crate::record_store::{
    DatabaseFinding, DatabaseReport, Loss, Lost, RecordIssue, Unfit, VaultRecords, VaultRecordsConfig, not_lost,
};
use crate::server::VaultClock;
use crate::{Config, ServerClock};

/// What rebuilding from notes cannot give back.
pub(crate) const LOSSES: &str = "a change made to a record after its note was last written would be lost, as would any \
     record with no note, and the key of a deleted record could be used again";
/// What is said of the notes of a base that no longer writes them.
pub(crate) const STALE_NOTES: &str =
    "this base declares secondary: none, so no note has been written for its recent changes and its notes may be old";

/// The record stores of every configured vault, to be looked at.
pub(crate) fn inspector(
    value: &Config,
    roots: &VaultSet,
    filesystem: &Filesystem,
) -> Result<VaultRecords, DoctorError> {
    let state_directories = value
        .vaults
        .iter()
        .zip(roots.iter())
        .map(|(vault, root)| crate::state_dir::resolve_state_directory(vault.state_directory.as_deref(), root.path()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(VaultRecords::from(VaultRecordsConfig {
        roots: roots.clone(),
        files: filesystem.clone(),
        state_directories,
        clock: VaultClock::from(LocalClockInput {
            clock: ServerClock::default(),
            zone: OperatorTimeZone::try_from(&value.server)?,
        }),
    }))
}

/// The record database checks of the vault at `index`, named `vault`.
pub(super) fn checks(records: &VaultRecords, index: usize, vault: &str) -> Result<Vec<DoctorCheck>, DoctorError> {
    let report = records.database_report(VaultRootId::try_from(index)?);
    let checks = match report {
        Ok(report) => report_checks(&report, vault),
        Err(issue) => vec![unchecked(&issue)],
    };
    Ok(checks.into_iter().map(|check| check.for_vault(index, vault)).collect())
}

fn unchecked(issue: &RecordIssue) -> DoctorCheck {
    DoctorCheck::fail(
        DoctorKind::RecordDatabases,
        format!("the record databases could not be checked: {issue} ({})", issue.code()),
        issue.remediation(),
    )
}

fn report_checks(report: &DatabaseReport, vault: &str) -> Vec<DoctorCheck> {
    if report.findings.is_empty() {
        return match report.sound {
            0 => Vec::new(),
            count => vec![DoctorCheck::pass(
                DoctorKind::RecordDatabases,
                format!("every record database can be read ({count} in use)"),
            )],
        };
    }
    report.findings.iter().map(|finding| check(finding, vault)).collect()
}

fn check(finding: &DatabaseFinding, vault: &str) -> DoctorCheck {
    match finding {
        DatabaseFinding::Lost { base, lost } => lost_check(base, lost, vault),
        DatabaseFinding::Unusable { base, condition } => unusable_check(base, condition),
        DatabaseFinding::Shared { base } => refused(
            DoctorKind::RecordDatabaseShared,
            &RecordIssue::DatabaseShared { base: base.clone() },
        ),
        DatabaseFinding::Stranded { sidecar } => refused(
            DoctorKind::RecordSidecarStranded,
            &RecordIssue::SidecarStranded {
                sidecar: sidecar.clone(),
            },
        ),
        DatabaseFinding::Unnamed { issue } => refused(DoctorKind::RecordDatabaseUnnamed, issue),
        DatabaseFinding::Orphaned {
            database,
            gone,
            condition,
        } => orphaned_check(database.as_ref(), gone, condition),
        DatabaseFinding::Ambiguous { base } => refused(
            DoctorKind::RecordDatabaseAmbiguous,
            &RecordIssue::DatabaseAmbiguous { base: base.clone() },
        ),
        DatabaseFinding::FolderChanged { base, folder } => refused(
            DoctorKind::RecordFolderChanged,
            &RecordIssue::FolderChanged {
                base: base.clone(),
                folder: folder.clone(),
            },
        ),
        DatabaseFinding::Refused { base, issue } => marked_check(base, issue),
        DatabaseFinding::ImportIncomplete { base, unfit } => import_check(base, unfit),
        DatabaseFinding::Unused { database, condition } => unused_check(database.as_ref(), condition),
    }
}

/// A finding that is a refusal the record tools give too, which only the operator can settle.
fn refused(kind: DoctorKind, issue: &RecordIssue) -> DoctorCheck {
    DoctorCheck::fail(
        kind,
        format!("{issue} ({})", issue.code()),
        format!("{} doctor_resolve does not act on this.", issue.remediation()),
    )
}

/// A base refused because of a marker, whose sidecar no longer declares what would be rebuilt, or whose markers cannot
/// be read.
fn marked_check(base: &str, issue: &RecordIssue) -> DoctorCheck {
    let kind = match issue.code() {
        "records/database-missing" => DoctorKind::RecordDatabaseMissing,
        "records/database-damaged" => DoctorKind::RecordDatabaseDamaged,
        "records/invalid-marker" | "records/storage" => DoctorKind::RecordDatabases,
        _ => DoctorKind::RecordDatabaseUnreadable,
    };
    let declare = match kind {
        DoctorKind::RecordDatabaseMissing | DoctorKind::RecordDatabaseDamaged => {
            "Put primary: sqlite and its template back in the base's sidecar before asking doctor_resolve. "
        }
        _ => "",
    };
    DoctorCheck::fail(
        kind,
        format!("{base}: {issue} ({})", issue.code()),
        format!(
            "{declare}{} doctor_resolve does not act on this as it stands.",
            issue.remediation()
        ),
    )
}

/// A marker left with its base gone, and the database it names, if that is still there.
fn orphaned_check(database: &str, gone: &str, condition: &DatabaseCondition) -> DoctorCheck {
    let state = not_lost(condition).map_or_else(
        || {
            if *condition == DatabaseCondition::Missing {
                "the database is missing (records/database-missing)".to_owned()
            } else {
                "the database is damaged (records/database-damaged)".to_owned()
            }
        },
        |(why, code)| format!("{why} ({code})"),
    );
    DoctorCheck::fail(
        DoctorKind::RecordDatabaseUnused,
        format!(
            "{gone} is no longer in the vault, and the marker records/{database}.primary in the state directory says \
             records/{database}.sqlite holds its records: {state}"
        ),
        format!(
            "Put {gone} and its .md sidecar back. If its records are not wanted, stop the server and remove \
             records/{database}.sqlite, with any journal beside it, and records/{database}.primary from the state \
             directory. doctor_resolve does not act on this."
        ),
    )
}

fn import_check(base: &str, unfit: &Unfit) -> DoctorCheck {
    let issue = RecordIssue::ImportIncomplete {
        base: base.to_owned(),
        unfit: unfit.clone(),
    };
    if *unfit == Unfit::default() {
        DoctorCheck::pass_advising(
            DoctorKind::RecordImportIncomplete,
            format!("{issue} ({})", issue.code()),
            "Nothing needs doing: the next write to the base, or the next server start, takes its notes into its \
             database.",
        )
    } else {
        refused(DoctorKind::RecordImportIncomplete, &issue)
    }
}

fn lost_check(base: &str, lost: &Lost, vault: &str) -> DoctorCheck {
    let (kind, state, code) = match lost.loss {
        Loss::Missing => (DoctorKind::RecordDatabaseMissing, "missing", "records/database-missing"),
        Loss::Damaged => (DoctorKind::RecordDatabaseDamaged, "damaged", "records/database-damaged"),
    };
    let restore = "Restore the database from a backup, which keeps every record. If the vault folder was moved or \
                   renamed, restore its state directory instead (move the old records folder to the new one, or set \
                   state_directory).";
    let mut message = format!("the record database of {base} is {state} ({code}): ");
    let action = if lost.notes == 0 {
        message.push_str("there are no notes in its folder to rebuild it from");
        format!("{restore} doctor_resolve cannot rebuild it.")
    } else if lost.unfit != Unfit::default() {
        let _ = write!(
            message,
            "its folder holds {} notes, and it cannot be rebuilt from them since {}",
            lost.notes, lost.unfit
        );
        format!(
            "{restore} Otherwise correct each note named, outside ContextOS, and run the doctor again; \
             doctor_resolve rebuilds nothing until every note fits."
        )
    } else {
        let _ = write!(
            message,
            "{} notes in its folder would be used to rebuild it, and all fit; if it is rebuilt, {LOSSES}",
            lost.notes
        );
        format!(
            "{restore} Otherwise, and only once you approve the loss, call doctor_resolve with path \
             \"{vault}://{base}\" and dry_run true to preview, then again without dry_run. Nothing else rebuilds it."
        )
    };
    if !lost.writes_notes && lost.notes > 0 {
        message.push_str("; ");
        message.push_str(STALE_NOTES);
    }
    DoctorCheck::fail(kind, message, action)
}

fn unusable_check(base: &str, condition: &DatabaseCondition) -> DoctorCheck {
    let kind = DoctorKind::RecordDatabaseUnreadable;
    let (why, code) = not_lost(condition).unwrap_or((
        "it is a damaged copy of the notes, which still hold every record",
        "records/database-damaged",
    ));
    let message = format!("the record database of {base} cannot be used: {why} ({code})");
    let action = match condition {
        // Each clears by itself.
        DatabaseCondition::Busy | DatabaseCondition::Interrupted => {
            return DoctorCheck::pass_advising(
                kind,
                format!("not checked: {message}"),
                "Run the doctor again once the database has been used. doctor_resolve does not act on this.",
            );
        }
        DatabaseCondition::Empty => {
            "Restore the database from a backup. To rebuild it from notes instead, move the empty file aside, \
             keeping it, and run the doctor again."
        }
        DatabaseCondition::Incompatible => "Update every contextos on this host to the same version, and retry.",
        DatabaseCondition::Damaged => {
            "Move the damaged file aside, keeping it; the database is then built again from the notes."
        }
        DatabaseCondition::Missing | DatabaseCondition::Sound(_) | DatabaseCondition::Unreadable => {
            "Make the database file and its folder readable and writable by the account that runs contextos."
        }
    };
    DoctorCheck::fail(kind, message, format!("{action} doctor_resolve does not act on this."))
}

fn unused_check(database: &str, condition: &DatabaseCondition) -> DoctorCheck {
    let kind = DoctorKind::RecordDatabaseUnused;
    let file = format!("records/{database}.sqlite in the state directory");
    match condition {
        DatabaseCondition::Sound(summary) if summary.role == DatabaseRole::Secondary || !summary.holds_records => {
            DoctorCheck::pass_advising(
                kind,
                format!(
                    "no base names {file}, last used by {}; it holds no record that is not elsewhere",
                    summary.owner.base
                ),
                format!(
                    "It may be removed by hand, along with its marker records/{database}.primary if there is one. \
                     doctor_resolve does not act on this."
                ),
            )
        }
        DatabaseCondition::Sound(summary) => DoctorCheck::fail(
            kind,
            format!(
                "no base names {file}, which holds records last used by {}",
                summary.owner.base
            ),
            format!(
                "To use its records again, put back that base's .base file and sidecar with database_id: {database}. \
                 doctor_resolve does not act on this, and nothing removes the file."
            ),
        ),
        _ => DoctorCheck::fail(
            kind,
            format!("no base names {file}, and it cannot be read, so whose it was is not known"),
            "Keep the file if it may hold records you need. doctor_resolve does not act on this.",
        ),
    }
}
