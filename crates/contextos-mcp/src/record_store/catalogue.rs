//! The bases of one vault and what each declares, read once and read again only when one of their files changes.
//!
//! Every `.base` file is found the first time the vault is asked about, and again whenever a record database appears
//! that was not there before, since another server on the vault may have made its base. Otherwise a base is looked at again only by
//! comparing the metadata of its `.base` file, sidecar, and template with what was seen last: for a question about one
//! path, the bases whose records folder holds it; for an enumeration or a write, which list the records, every base. A
//! vault with no base costs nothing after the first look.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use contextos_fs::FileVersion;
use contextos_records::database_files;

use super::declaration::{BaseToRead, Declaration, Declared, DeclaringVault, sidecar_of};

/// The most folders below the vault root a base is looked for in.
const MAX_DEPTH: usize = 64;

/// The versions of a base's `.base` file, sidecar, and template, `None` for one that is not there.
type Seen = [Option<FileVersion>; 3];

#[derive(Debug, Default)]
struct Watched {
    seen: Seen,
    /// `None` until the base has been read.
    declared: Option<Declared>,
}

/// Which bases a question needs to be up to date.
#[derive(Clone, Copy)]
pub(super) enum Concern<'a> {
    Every,
    /// The base or sidecar at this path, and the bases whose folder holds it.
    Path(&'a str),
}

#[derive(Debug, Default)]
pub(super) struct Catalogue {
    discovered: bool,
    /// The record databases there were when the vault was last searched for bases.
    databases: BTreeSet<PathBuf>,
    bases: BTreeMap<String, Watched>,
}

impl Catalogue {
    /// Takes note of a `.base` path, so that a base made after discovery is looked at.
    pub(super) fn watch(&mut self, base: &str) {
        self.bases.entry(base.to_owned()).or_default();
    }

    pub(super) fn refresh(&mut self, vault: DeclaringVault<'_>, concern: Concern<'_>) {
        // Listed before the search, so that a database appearing during it brings about another.
        let databases = database_files(vault.state_directory).unwrap_or_else(|error| {
            tracing::warn!(kind = %error.kind(), "the record databases could not be listed");
            self.databases.clone()
        });
        if !self.discovered || !databases.is_subset(&self.databases) {
            for base in discover(vault.root.path()) {
                self.watch(&base);
            }
            self.discovered = true;
        }
        self.databases = databases;
        for (base, watched) in &mut self.bases {
            let concerned = match (concern, &watched.declared) {
                (Concern::Every, _) | (_, None) => true,
                (Concern::Path(path), Some(declared)) => {
                    path == base
                        || path == sidecar_of(base)
                        || declared
                            .folder
                            .as_ref()
                            .is_some_and(|folder| folder.holds(path) || folder.covers(path))
                }
            };
            if !concerned {
                continue;
            }
            let template = watched
                .declared
                .as_ref()
                .and_then(|declared| declared.template.as_deref());
            let seen = versions(vault, base, template);
            // A base that cannot be served is read every time, since its remedy may be a file not watched.
            let settled = watched
                .declared
                .as_ref()
                .is_some_and(|declared| !matches!(declared.declaration, Declaration::Unusable(_)));
            if settled && seen == watched.seen {
                continue;
            }
            if seen[0].is_none() {
                watched.seen = seen;
                watched.declared = Some(Declared {
                    declaration: Declaration::Notes,
                    folder: None,
                    template: None,
                });
                continue;
            }
            let declared = Declared::from(BaseToRead {
                vault,
                base,
                previous_folder: watched.declared.as_ref().and_then(|declared| declared.folder.clone()),
            });
            watched.seen = versions(vault, base, declared.template.as_deref());
            watched.declared = Some(declared);
        }
    }

    /// Every base that has been read.
    pub(super) fn bases(&self) -> impl Iterator<Item = (&str, &Declared)> {
        self.bases
            .iter()
            .filter_map(|(base, watched)| Some((base.as_str(), watched.declared.as_ref()?)))
    }

    /// Whether `note` is the sidecar of a known base.
    pub(super) fn is_sidecar(&self, note: &str) -> bool {
        note.strip_suffix(".md")
            .is_some_and(|stem| self.bases.contains_key(&format!("{stem}.base")))
    }
}

fn versions(vault: DeclaringVault<'_>, base: &str, template: Option<&str>) -> Seen {
    let version = |relative: &str| {
        std::fs::metadata(vault.root.path().join(relative))
            .ok()
            .map(|metadata| FileVersion::from(&metadata))
    };
    [version(base), version(&sidecar_of(base)), template.and_then(version)]
}

/// Every `.base` file below `root`, vault-relative with `/` separators. Links are not followed and folders whose name
/// starts with a dot are not entered. A folder that cannot be read is passed over: no record can be written into it
/// either.
fn discover(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut folders = vec![(root.to_path_buf(), String::new(), 0)];
    while let Some((folder, prefix, depth)) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(kind = %error.kind(), "a folder could not be searched for bases");
                continue;
            }
        };
        for entry in entries.flatten() {
            let (Ok(kind), Ok(name)) = (entry.file_type(), entry.file_name().into_string()) else {
                continue;
            };
            let relative = format!("{prefix}{name}");
            if kind.is_dir() && !name.starts_with('.') && depth < MAX_DEPTH {
                folders.push((entry.path(), format!("{relative}/"), depth + 1));
            } else if kind.is_file()
                && Path::new(&name)
                    .extension()
                    .is_some_and(|extension| extension == "base")
            {
                found.push(relative);
            }
        }
    }
    found
}
