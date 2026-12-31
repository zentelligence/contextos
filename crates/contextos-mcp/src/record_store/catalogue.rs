//! The bases of one vault and what each declares, read once and read again only when one of their files changes, and
//! judged against the register of the vault's database, which is read once at each refresh.
//!
//! Every `.base` file is found the first time the vault is asked about, again whenever another process has changed the
//! database, which is how a base another server made is found, and again whenever a registered base has gone or a base
//! of records no longer names itself, since either may have been renamed. Otherwise a base is looked at again only by
//! comparing the metadata of its `.base` file, sidecar, and template with what was seen last: for a question about one
//! path, the bases whose records folder holds it; for an enumeration or a write, which list the records, every base. A
//! vault with no base costs nothing after the first look.
//!
//! A sidecar left behind when its `.base` file alone was renamed is found at those same searches, and only when no
//! base holds the id of some row of records: then every note with no `.base` beside it is read for that id.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use contextos_fs::FileVersion;
use contextos_records::{Access, BaseId, BaseRole, Holdings, RecordsError, RegisteredBase};

use super::database::{Database, Seen};
use super::declaration::{
    BASE_ID, BaseToRead, Declaration, DeclaringVault, Folder, HeldId, Stated, Storage, sidecar_of,
};
use super::discovery::{Presence, discover, exists_exactly, presence, unpaired_notes};
use super::error::RecordIssue;
use super::ownership::{Declared, Judge, Register, Unusable};
use super::record_name;

/// The versions of a base's `.base` file, sidecar, and template, `None` for one that is not there.
type Versions = [Option<FileVersion>; 3];

#[derive(Debug, Default)]
struct Watched {
    seen: Versions,
    /// `None` until the base has been read, and once its `.base` file has gone.
    stated: Option<Stated>,
    /// Whether it has been looked at, there or not.
    read: bool,
    /// Whether its `.base` file could not be looked at when it was last read.
    unseen: bool,
}

impl Watched {
    /// Reads the base again if any of its files changed, returning whether it was a base of records and has gone, or
    /// no longer names itself.
    fn read(&mut self, vault: DeclaringVault<'_>, base: &str) -> bool {
        let template = self.stated.as_ref().and_then(|stated| stated.template.as_deref());
        let seen = versions(vault, base, template);
        // A base that cannot be served is read every time, since its remedy may be a file not watched.
        let settled = self.stated.as_ref().is_none_or(|stated| {
            matches!(
                stated.storage,
                Storage::Notes | Storage::Copy(Ok(_)) | Storage::Primary(Ok(_))
            )
        });
        if self.read && settled && seen == self.seen {
            return false;
        }
        self.read = true;
        self.unseen = seen[0].is_none() && presence(vault.root.path(), base) == Presence::Unseen;
        if self.unseen {
            self.seen = seen;
            self.lose_sight();
            return false;
        }
        if seen[0].is_none() {
            self.seen = seen;
            return self.gone();
        }
        let stated = Stated::from(BaseToRead {
            vault,
            base,
            previous_folder: self.stated.as_ref().and_then(|stated| stated.folder.clone()),
        });
        self.seen = versions(vault, base, stated.template.as_deref());
        // A sidecar that held an id and is no longer there to do so may have been renamed.
        let id_lost = stated.id == HeldId::Absent
            && self
                .stated
                .as_ref()
                .is_some_and(|previous| previous.id != HeldId::Absent);
        self.stated = Some(stated);
        id_lost
    }

    /// Notes that the base is there and cannot be looked at, keeping what was last known of it.
    fn lose_sight(&mut self) {
        let known = self.stated.take().unwrap_or_default();
        // A copy is served from its notes, which lie in another folder than this one may be.
        let records = matches!(
            known.storage,
            Storage::Primary(_) | Storage::Refused(_) | Storage::Unreadable { records: true }
        );
        self.stated = Some(Stated {
            storage: Storage::Unreadable { records },
            ..known
        });
    }

    /// Notes that there is no such base, returning whether there was one of records.
    fn gone(&mut self) -> bool {
        self.stated
            .take()
            .is_some_and(|stated| stated.id != HeldId::Absent || !matches!(stated.storage, Storage::Notes))
    }
}

/// Which bases a question needs to be up to date.
#[derive(Clone, Copy)]
pub(super) enum Concern<'a> {
    Every,
    /// The base or sidecar at this path, and the bases whose folder holds it.
    Path(&'a str),
    /// What [`Concern::Path`] needs for each file directly in this folder.
    Folder(&'a str),
}

impl Concern<'_> {
    /// Whether the question needs the base at `base`, whose records folder is `folder`, to be up to date.
    fn touches(self, base: &str, folder: Option<&Folder>) -> bool {
        match self {
            Self::Every => true,
            Self::Path(path) => {
                path == base
                    || path == sidecar_of(base)
                    || folder.is_some_and(|folder| folder.holds(path) || folder.covers(path))
            }
            Self::Folder(walked) => {
                // The base's sidecar lies beside it, and a records folder may bear the name of a note.
                parent_of(base) == walked
                    || folder.is_some_and(|folder| {
                        folder.covers(walked) || (parent_of(&folder.path) == walked && record_name(&folder.path))
                    })
            }
        }
    }
}

/// Where a refresh reads from.
#[derive(Clone, Copy)]
pub(super) struct Sources<'a> {
    pub(super) vault: DeclaringVault<'a>,
    pub(super) database: &'a Database,
    pub(super) access: Access,
}

#[derive(Debug, Default)]
pub(super) struct Catalogue {
    discovered: bool,
    /// The database as it stood when the vault was last searched for bases.
    seen: Option<Seen>,
    /// The registered bases whose `.base` files were not there at the last search.
    gone: BTreeSet<String>,
    bases: BTreeMap<String, Watched>,
    /// Sidecars left with no `.base` file beside them, by the path that file would have, with the row each names.
    stranded: BTreeMap<String, RegisteredBase>,
    /// Each base as it stands at the last refresh.
    declared: BTreeMap<String, Declared>,
    /// How many times the bases have been asked about, for tests of what a walk of a folder costs.
    #[cfg(test)]
    pub(super) refreshes: usize,
    /// Run once, after the register is read and before the bases are judged, for tests of what happens in between.
    #[cfg(test)]
    pub(super) before_judging: Interruption,
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct Interruption(pub(super) Option<Box<dyn FnOnce() + Send>>);

#[cfg(test)]
impl std::fmt::Debug for Interruption {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_tuple("Interruption").field(&self.0.is_some()).finish()
    }
}

impl Catalogue {
    /// Takes note of a `.base` path, so that a base made after discovery is looked at.
    pub(super) fn watch(&mut self, base: &str) {
        self.bases.entry(base.to_owned()).or_default();
    }

    pub(super) fn refresh(&mut self, sources: Sources<'_>, concern: Concern<'_>) -> Register {
        #[cfg(test)]
        {
            self.refreshes += 1;
        }
        let vault = sources.vault;
        let (register, seen) = read_register(sources);
        let gone: BTreeSet<String> = rows(&register)
            .iter()
            .map(|row| &row.location.path)
            .filter(|path| presence(vault.root.path(), path) == Presence::Gone)
            .cloned()
            .collect();
        // Looking only, the connection is new each time and cannot tell what others changed.
        let mut searched = !self.discovered || seen != self.seen || sources.access == Access::Look || gone != self.gone;
        if searched {
            self.search(vault);
        }
        self.seen = seen;
        self.gone = gone;
        self.watch_registered(vault, rows(&register));
        if self.read_bases(vault, concern) {
            searched = true;
            self.search(vault);
            self.read_bases(vault, concern);
        }
        self.name_unseen(rows(&register));
        self.read_contested(vault, rows(&register));
        if searched {
            self.find_stranded(vault, rows(&register));
        }
        self.drop_reunited(vault);
        #[cfg(test)]
        if let Some(interrupt) = self.before_judging.0.take() {
            interrupt();
        }
        self.judge(sources, &register);
        register
    }

    fn search(&mut self, vault: DeclaringVault<'_>) {
        for base in discover(vault.root.path()) {
            self.watch(&base);
        }
        self.discovered = true;
    }

    /// Watches each base the register has and no search found, as a search passes over a folder it cannot list.
    fn watch_registered(&mut self, vault: DeclaringVault<'_>, rows: &[RegisteredBase]) {
        for row in rows.iter().filter(|row| row.role == BaseRole::Primary) {
            let path = &row.location.path;
            if !self.bases.contains_key(path) && !self.gone.contains(path) && exists_exactly(vault.root.path(), path) {
                self.watch(path);
            }
        }
    }

    /// Gives a base that cannot be looked at, and whose id was never read, the id registered at its path, so that no
    /// other base takes its records for those of a renamed one.
    fn name_unseen(&mut self, rows: &[RegisteredBase]) {
        for (base, watched) in &mut self.bases {
            if let Some(stated) = watched.stated.as_mut()
                && watched.unseen
                && stated.id == HeldId::Absent
                && let Some(row) = rows
                    .iter()
                    .find(|row| row.role == BaseRole::Primary && row.location.path == *base)
            {
                stated.id = HeldId::Valid(row.id.clone());
            }
        }
    }

    /// Brings the bases the question concerns up to date, returning whether a base of records has gone.
    fn read_bases(&mut self, vault: DeclaringVault<'_>, concern: Concern<'_>) -> bool {
        let mut gone = false;
        let declared = &self.declared;
        for (base, watched) in &mut self.bases {
            let folder = declared
                .get(base)
                .and_then(|declared| declared.folder.as_ref())
                .or_else(|| watched.stated.as_ref().and_then(|stated| stated.folder.as_ref()));
            if !watched.read || concern.touches(base, folder) {
                gone |= watched.read(vault, base);
            }
        }
        gone
    }

    /// Reads again every base whose claim to a row is in question, whatever the question concerns: one that holds an
    /// id another holds too, or one recorded at another path, with whatever is at that path.
    fn read_contested(&mut self, vault: DeclaringVault<'_>, rows: &[RegisteredBase]) {
        let mut holders: BTreeMap<&BaseId, Vec<&String>> = BTreeMap::new();
        for (base, watched) in &self.bases {
            if let Some(id) = watched.stated.as_ref().and_then(|stated| stated.id.valid()) {
                holders.entry(id).or_default().push(base);
            }
        }
        let mut contested: BTreeSet<String> = BTreeSet::new();
        for (id, bases) in holders {
            let recorded = rows.iter().find(|row| row.id == *id).map(|row| &row.location.path);
            if bases.len() > 1 || recorded.is_some_and(|recorded| bases.first() != Some(&recorded)) {
                contested.extend(bases.into_iter().cloned());
                contested.extend(recorded.cloned());
            }
        }
        for base in contested {
            let watched = self.bases.entry(base.clone()).or_default();
            // A file system that ignores case still answers for a file renamed only in case.
            if exists_exactly(vault.root.path(), &base) {
                watched.read(vault, &base);
            } else {
                watched.read = true;
                watched.seen = Versions::default();
                watched.gone();
            }
        }
    }

    /// Whether any base's sidecar holds `id`.
    fn held(&self, id: &BaseId) -> bool {
        self.bases
            .values()
            .any(|watched| watched.stated.as_ref().and_then(|stated| stated.id.valid()) == Some(id))
    }

    fn find_stranded(&mut self, vault: DeclaringVault<'_>, rows: &[RegisteredBase]) {
        let unheld: Vec<&RegisteredBase> = rows
            .iter()
            .filter(|row| row.role == BaseRole::Primary && !self.held(&row.id))
            .collect();
        if unheld.is_empty() {
            return;
        }
        for sidecar in unpaired_notes(vault.root.path()) {
            if !vault.text(&sidecar).is_some_and(|(text, _)| text.contains(BASE_ID)) {
                continue;
            }
            let Some(facts) = vault.sidecar_facts(&sidecar) else {
                continue;
            };
            if let Some(row) = unheld.iter().find(|row| facts.id() == Some(&row.id)) {
                let base = format!("{}.base", sidecar.strip_suffix(".md").unwrap_or(&sidecar));
                self.stranded.insert(base, (*row).clone());
            }
        }
    }

    /// Forgets each stranded sidecar that is no longer stranded.
    fn drop_reunited(&mut self, vault: DeclaringVault<'_>) {
        let Self { stranded, bases, .. } = self;
        stranded.retain(|base, row| {
            !vault.root.path().join(base).is_file()
                && !bases
                    .values()
                    .any(|watched| watched.stated.as_ref().and_then(|stated| stated.id.valid()) == Some(&row.id))
                && vault
                    .sidecar_facts(&sidecar_of(base))
                    .is_some_and(|facts| facts.id() == Some(&row.id))
        });
    }

    fn judge(&mut self, sources: Sources<'_>, register: &Register) {
        let record_paths = |id: &BaseId| {
            sources.database.with(sources.access, |database| {
                let (database, _) = database.ok_or(RecordsError::Missing)?;
                Ok(database.record_paths(id)?)
            })
        };
        let holdings = |id: &BaseId| {
            sources
                .database
                .with(sources.access, |database| {
                    Ok(database.map(|(database, _)| database.holdings(id)).transpose()?)
                })
                .unwrap_or_else(|issue: RecordIssue| {
                    tracing::warn!(code = issue.code(), "what a base holds could not be told");
                    None
                })
                // Unable to tell, a base is taken to hold records, so that it is refused rather than taken for new.
                .unwrap_or(Holdings {
                    holds_records: true,
                    counted_keys: true,
                })
        };
        let judge = Judge {
            vault: sources.vault,
            register,
            bases: self
                .bases
                .iter()
                .filter_map(|(base, watched)| Some((base.as_str(), watched.stated.as_ref()?)))
                .collect(),
            record_paths: &record_paths,
            holdings: &holdings,
            stranded: self.stranded.values().map(|row| &row.id).collect(),
        };
        let mut declared = judge.judge();
        for (base, row) in &self.stranded {
            let sidecar = sidecar_of(base);
            declared.insert(
                base.clone(),
                Declared {
                    declaration: Declaration::Unusable(Arc::new(RecordIssue::SidecarStranded { sidecar })),
                    folder: Some(Folder::from(&row.location)),
                    template: None,
                    row: Some(row.clone()),
                    copy: false,
                },
            );
        }
        self.declared = declared;
    }

    /// Every base there is, as last refreshed.
    pub(super) fn bases(&self) -> impl Iterator<Item = (&str, &Declared)> {
        self.declared.iter().map(|(base, declared)| (base.as_str(), declared))
    }

    pub(super) fn declared(&self, base: &str) -> Option<&Declared> {
        self.declared.get(base)
    }

    /// What the files of the base at `base` say, when it is there.
    pub(super) fn stated(&self, base: &str) -> Option<&Stated> {
        self.bases.get(base)?.stated.as_ref()
    }

    /// Whether `note` is the sidecar of a known base.
    pub(super) fn is_sidecar(&self, note: &str) -> bool {
        note.strip_suffix(".md")
            .is_some_and(|stem| self.declared.contains_key(&format!("{stem}.base")))
    }
}

fn rows(register: &Register) -> &[RegisteredBase] {
    match register {
        Register::Rows(rows) => rows,
        Register::Absent | Register::Unusable(_) => &[],
    }
}

/// The register as it stands, with what tells a later reading whether another process has changed the database since.
fn read_register(sources: Sources<'_>) -> (Register, Option<Seen>) {
    let unusable = |why| (Register::Unusable(Arc::new(why)), None);
    if sources.database.directory().is_none() {
        return unusable(Unusable::InState);
    }
    let read = sources.database.with(sources.access, |database| {
        database
            .map(|(database, seen)| Ok((database.registered()?, seen)))
            .transpose()
    });
    match read {
        Ok(None) => (Register::Absent, None),
        Ok(Some((rows, seen))) => (Register::Rows(rows.into()), Some(seen)),
        Err(RecordIssue::Database(error)) => unusable(Unusable::Database(error)),
        Err(issue) => {
            tracing::warn!(code = issue.code(), "the vault's record database could not be read");
            unusable(Unusable::Database(RecordsError::Damaged))
        }
    }
}

/// The folder the vault-relative `path` is directly in.
fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn versions(vault: DeclaringVault<'_>, base: &str, template: Option<&str>) -> Versions {
    let version = |relative: &str| {
        std::fs::metadata(vault.root.path().join(relative))
            .ok()
            .map(|metadata| FileVersion::from(&metadata))
    };
    [version(base), version(&sidecar_of(base)), template.and_then(version)]
}

#[cfg(test)]
#[path = "catalogue_test.rs"]
mod tests;
