//! What a vault's checks could not look at, and what that makes of them. A check that could not look everywhere it
//! looks is failed, naming the folders, and nothing found in such a vault is left for `doctor_resolve` to do: each of
//! its repairs reads or writes the vault as a whole, and would act on what was never seen.

use contextos_core::{VaultPath, VaultRoot};
use contextos_fs::{Filesystem, is_entered};

use super::{DoctorCheck, DoctorError, DoctorStatus};
use crate::doctor_kind::DoctorKind;

/// Where a vault keeps its settings. Walks leave it out, though checks read from it.
const SETTINGS: &str = ".contextos";

/// How many folders a message names before it counts the rest.
const NAMED: usize = 10;

/// Where a check looks, as folders of the vault.
#[derive(Clone, Copy)]
pub(super) enum Looks {
    Everywhere,
    /// Nowhere but at, above, or below these.
    In(&'static [&'static str]),
}

/// The folders of one vault that cannot be entered.
#[derive(Debug, Default)]
pub(super) struct Unentered {
    folders: Vec<String>,
}

impl Unentered {
    /// Those of the vault whose root is `root`, addressed by `path`.
    pub(super) fn of(filesystem: &Filesystem, root: &VaultRoot, path: &VaultPath) -> Result<Self, DoctorError> {
        let mut folders = filesystem.unentered_folders(path)?;
        if !is_entered(&root.path().join(SETTINGS)) && !folders.iter().any(|folder| folder == SETTINGS) {
            folders.insert(0, SETTINGS.to_owned());
        }
        Ok(Self { folders })
    }

    /// The folders that keep a check from seeing all it looks at, as a message names them.
    fn bearing_on(&self, looks: Looks) -> Option<String> {
        let within = |below: &str, above: &str| below.strip_prefix(above).is_some_and(|rest| rest.starts_with('/'));
        let bearing: Vec<&str> = self
            .folders
            .iter()
            .map(String::as_str)
            .filter(|folder| match looks {
                Looks::Everywhere => true,
                Looks::In(scopes) => scopes
                    .iter()
                    .any(|scope| folder == scope || within(folder, scope) || within(scope, folder)),
            })
            .collect();
        let more = bearing.len().saturating_sub(NAMED);
        let mut named = bearing.into_iter().take(NAMED).collect::<Vec<_>>().join(", ");
        if more > 0 {
            named = format!("{named}, and {more} more");
        }
        (!named.is_empty()).then_some(named)
    }

    /// Whether anything a check looking there needs cannot be seen.
    pub(super) fn hides(&self, looks: Looks) -> bool {
        self.bearing_on(looks).is_some()
    }

    /// `check` as it stands when it looked everywhere it looks, and otherwise failed, saying where it did not.
    pub(super) fn judge(&self, check: DoctorCheck, looks: Looks) -> DoctorCheck {
        let Some(folders) = self.bearing_on(looks) else {
            return check;
        };
        let enter =
            format!("Let the server list and enter {folders}, or move it out of the vault, and run the doctor again.");
        DoctorCheck {
            status: DoctorStatus::Fail,
            message: format!("{}; not checked: {folders}, which cannot be entered", check.message),
            action: Some(match (check.status, check.action) {
                (DoctorStatus::Fail, Some(action)) => format!("{enter} Then: {action}"),
                _ => enter,
            }),
            auto_fixable: false,
            remediation: None,
            ..check
        }
    }

    /// As [`Self::judge`], for a check that may have been stopped altogether by what it could not enter.
    pub(super) fn attempted(
        &self,
        kind: DoctorKind,
        looks: Looks,
        check: Result<DoctorCheck, DoctorError>,
    ) -> Result<DoctorCheck, DoctorError> {
        match check {
            Err(error) if self.hides(looks) => Ok(self.judge(DoctorCheck::pass(kind, error.to_string()), looks)),
            check => check.map(|check| self.judge(check, looks)),
        }
    }

    /// `check` with nothing left to be done about it unasked, when any part of the vault cannot be seen.
    pub(super) fn withhold(&self, check: DoctorCheck) -> DoctorCheck {
        let Some(folders) = self.bearing_on(Looks::Everywhere).filter(|_| check.auto_fixable) else {
            return check;
        };
        let left = format!("doctor_resolve leaves this as it is while {folders} cannot be entered.");
        DoctorCheck {
            action: Some(match check.action {
                Some(action) => format!("{action} {left}"),
                None => left,
            }),
            auto_fixable: false,
            remediation: None,
            ..check
        }
    }
}
