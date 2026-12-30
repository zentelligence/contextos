//! The doctor's record database checks: whether the database of each base that keeps records in SQLite can be read and
//! is that base's own. Looking changes nothing. A vault with no such base and no record database gets none of these
//! checks, unless part of it cannot be searched for a sidecar such a base left behind.
//!
//! None is ever auto-fixable. The one `doctor_resolve` can act on, a primary database that is missing or damaged, needs
//! the operator's approval, which naming the base in its `path` gives.

use std::fmt::Write as _;

use contextos_core::{LocalClockInput, OperatorTimeZone, VaultRootId, VaultSet};
use contextos_fs::Filesystem;

use crate::doctor::{DoctorCheck, DoctorError};
use crate::doctor_kind::DoctorKind;
use crate::record_store::{
    DatabaseFinding, DatabaseReport, Loss, Lost, RecordIssue, Unfit, VaultRecords, VaultRecordsConfig,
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
    let directories = crate::state_dir::vault_directories(&value.vaults, roots.iter())
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    Ok(VaultRecords::from(VaultRecordsConfig {
        roots: roots.clone(),
        files: filesystem.clone(),
        directories,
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
        format!("the record database could not be checked: {issue} ({})", issue.code()),
        issue.remediation(),
    )
}

fn report_checks(report: &DatabaseReport, vault: &str) -> Vec<DoctorCheck> {
    if report.findings.is_empty() {
        return match report.sound {
            0 => Vec::new(),
            count => vec![DoctorCheck::pass(
                DoctorKind::RecordDatabases,
                format!("the record database can be read ({count} bases keep their records in it)"),
            )],
        };
    }
    report.findings.iter().map(|finding| check(finding, vault)).collect()
}

fn check(finding: &DatabaseFinding, vault: &str) -> DoctorCheck {
    match finding {
        DatabaseFinding::Lost { base, lost } => lost_check(base, lost, vault),
        DatabaseFinding::Unusable { base, issue, empty } => unusable_check(base, issue, *empty),
        DatabaseFinding::Refused { base, issue } => refused_about(DoctorKind::RecordBaseRefused, base, issue),
        DatabaseFinding::Misplaced { base, issue } => refused_about(DoctorKind::RecordDatabaseLocation, base, issue),
        DatabaseFinding::Copied { base } => refused(
            DoctorKind::RecordDatabaseShared,
            &RecordIssue::BaseCopied {
                base: base.clone(),
                original: String::new(),
                own: None,
            },
        ),
        DatabaseFinding::Stranded { sidecar } => refused(
            DoctorKind::RecordSidecarStranded,
            &RecordIssue::SidecarStranded {
                sidecar: sidecar.clone(),
            },
        ),
        DatabaseFinding::Unsearched { unsearched } => DoctorCheck::pass_advising(
            DoctorKind::RecordSidecarStranded,
            format!(
                "not checked: whether a base of records left its sidecar behind cannot be told, since {unsearched} \
                 cannot be searched"
            ),
            "Let the server list and read it, or move it out of the vault, and run the doctor again.",
        ),
        DatabaseFinding::Unnamed { issue } => refused(DoctorKind::RecordDatabaseUnnamed, issue),
        DatabaseFinding::FolderChanged { base, folder } => refused(
            DoctorKind::RecordFolderChanged,
            &RecordIssue::FolderChanged {
                base: base.clone(),
                folder: folder.clone(),
            },
        ),
        DatabaseFinding::ImportIncomplete { base, unfit } => import_check(base, unfit),
        DatabaseFinding::Unused {
            base,
            holds_records: false,
            ..
        } => DoctorCheck::pass_advising(
            DoctorKind::RecordDatabaseUnused,
            format!("{base} is no longer in the vault; the database holds nothing for it that is not elsewhere"),
            "Nothing needs doing. doctor_resolve does not act on this.",
        ),
        DatabaseFinding::Unused { base, id, .. } => DoctorCheck::fail(
            DoctorKind::RecordDatabaseUnused,
            format!("{base} is no longer in the vault, and the database holds records for it that no base names"),
            format!(
                "To use them again, put back that base's .base file and its sidecar with base_id: {id} and primary: \
                 sqlite. doctor_resolve does not act on this, and nothing removes them."
            ),
        ),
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

fn refused_about(kind: DoctorKind, base: &str, issue: &RecordIssue) -> DoctorCheck {
    DoctorCheck::fail(
        kind,
        format!("{base}: {issue} ({})", issue.code()),
        format!("{} doctor_resolve does not act on this.", issue.remediation()),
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
            "Nothing needs doing: the next write to the base, or the next server start, takes its notes into the \
             database.",
        )
    } else {
        refused(DoctorKind::RecordImportIncomplete, &issue)
    }
}

/// A damaged database that still gives up every record of a base, which a rebuild carries across as they are.
fn whole_check(base: &str, vault: &str) -> DoctorCheck {
    DoctorCheck::fail(
        DoctorKind::RecordDatabaseDamaged,
        format!(
            "{base}: the database is damaged (records/database-damaged), and every record of this base can still be \
             read in full"
        ),
        format!(
            "Call doctor_resolve with path \"{vault}://{base}\" and dry_run true to preview, then again without \
             dry_run: it builds a new database with these records as they are, reading no note, and keeps the damaged \
             file. Restoring a backup of bases.sqlite instead would lose what changed since it was made."
        ),
    )
}

fn lost_check(base: &str, lost: &Lost, vault: &str) -> DoctorCheck {
    if lost.whole {
        return whole_check(base, vault);
    }
    let (kind, state, code) = match lost.loss {
        Loss::Missing => (
            DoctorKind::RecordDatabaseMissing,
            "the database is missing",
            "records/database-missing",
        ),
        Loss::Damaged => (
            DoctorKind::RecordDatabaseDamaged,
            "the database is damaged",
            "records/database-damaged",
        ),
        Loss::Absent => (
            DoctorKind::RecordDatabaseMissing,
            "the database no longer has the base",
            "records/base-missing",
        ),
    };
    let restore = "Restore bases.sqlite from a backup of the vault's sqlite directory, which keeps every record. If \
                   the vault folder was moved or renamed, move its old sqlite directory to the new default, or set \
                   sqlite_directory to it.";
    let mut message = format!("the records of {base} are lost, since {state} ({code}): ");
    let action = if lost.notes == 0 {
        message.push_str("there are no notes in its folder to rebuild them from");
        format!("{restore} doctor_resolve cannot rebuild them.")
    } else if lost.unfit != Unfit::default() {
        let _ = write!(
            message,
            "its folder holds {} notes, and they cannot be rebuilt from them since {}",
            lost.notes, lost.unfit
        );
        format!(
            "{restore} Otherwise correct each note named, outside ContextOS, and run the doctor again; \
             doctor_resolve rebuilds nothing until every note fits."
        )
    } else {
        let _ = write!(
            message,
            "{} notes in its folder would be used to rebuild them, and all fit; if they are rebuilt, {LOSSES}",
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

fn unusable_check(base: &str, issue: &RecordIssue, empty: bool) -> DoctorCheck {
    let kind = DoctorKind::RecordDatabaseUnreadable;
    let message = format!("{base}: {issue} ({})", issue.code());
    if empty {
        return DoctorCheck::fail(
            kind,
            format!("{message}: the file is empty"),
            "Restore the database from a backup. To rebuild it from notes instead, move the empty file aside, \
             keeping it, and run the doctor again. doctor_resolve does not act on this.",
        );
    }
    // Each of these clears by itself.
    if matches!(issue.code(), "records/database-busy" | "records/database-interrupted") {
        return DoctorCheck::pass_advising(
            kind,
            format!("not checked: {message}"),
            "Run the doctor again once the database has been used. doctor_resolve does not act on this.",
        );
    }
    DoctorCheck::fail(
        kind,
        message,
        format!("{} doctor_resolve does not act on this.", issue.remediation()),
    )
}
