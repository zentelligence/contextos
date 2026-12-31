//! Looking through a vault's folders for the files a base is made of. Links are not followed and folders whose name
//! starts with a dot are not entered. Serving passes over what cannot be looked at, since no record can be written
//! into it either; [`search`] also names it, for a question that turns on there being nothing there.

use std::io::ErrorKind;
use std::path::Path;

/// The most folders below the starting one that are entered.
const MAX_DEPTH: usize = 64;

/// What a search of a folder found.
pub(super) struct Search {
    /// Every file below the folder, by its path below it.
    pub(super) files: Vec<String>,
    /// The first folder or file that could not be looked at, when the search could not look everywhere.
    pub(super) unsearched: Option<String>,
}

/// Every `.base` file below `folder`, by its path below it, with `/` separators.
pub(super) fn discover(folder: &Path) -> Vec<String> {
    files(folder)
        .into_iter()
        .filter(|path| has_extension(path, "base"))
        .collect()
}

/// Every `.md` file below `folder` with no `.base` file of its name beside it, by its path below it.
pub(super) fn unpaired_notes(folder: &Path) -> Vec<String> {
    unpaired_among(folder, files(folder))
}

/// Those of `files`, found below `folder`, that are `.md` files with no `.base` file of their name beside them.
pub(super) fn unpaired_among(folder: &Path, files: Vec<String>) -> Vec<String> {
    files
        .into_iter()
        .filter(|path| has_extension(path, "md") && !folder.join(path).with_extension("base").is_file())
        .collect()
}

/// Whether there is a file at a path, as far as this process can tell.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Presence {
    There,
    Gone,
    /// It cannot be looked at, as in a folder that may not be entered. It is never taken for gone.
    Unseen,
}

pub(super) fn presence(root: &Path, relative: &str) -> Presence {
    match root.join(relative).metadata() {
        Ok(metadata) if metadata.is_file() => Presence::There,
        Ok(_) => Presence::Gone,
        Err(error) if says_absent(error.kind()) => Presence::Gone,
        Err(_) => Presence::Unseen,
    }
}

/// Whether a failure to look at a path says that nothing can be there, rather than that it could not be told.
const fn says_absent(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::InvalidFilename
    )
}

/// Whether `relative` is a file below `root` under exactly that name, which a file system that ignores case would
/// otherwise say of a file since renamed only in case. In a folder that cannot be listed the name is taken as it is
/// spelt, and a file that cannot be looked at is taken to be there, since calling it gone would give away what it
/// holds.
pub(super) fn exists_exactly(root: &Path, relative: &str) -> bool {
    let mut folder = root.to_path_buf();
    for name in relative.split('/') {
        let named = std::fs::read_dir(&folder).map_or_else(
            |_| {
                let looked = folder.join(name).symlink_metadata();
                !looked.is_err_and(|error| says_absent(error.kind()))
            },
            |entries| entries.flatten().any(|entry| entry.file_name() == name),
        );
        if !named {
            return false;
        }
        folder.push(name);
    }
    presence(root, relative) != Presence::Gone
}

fn has_extension(path: &str, wanted: &str) -> bool {
    Path::new(path).extension().is_some_and(|extension| extension == wanted)
}

fn files(root: &Path) -> Vec<String> {
    search(root).files
}

/// Every file below `root`, and the first folder or file that could not be looked at.
pub(super) fn search(root: &Path) -> Search {
    let mut found = Vec::new();
    let mut unsearched: Option<String> = None;
    let mut unlooked = |path: &str| {
        let path = path.trim_end_matches('/');
        unsearched.get_or_insert_with(|| if path.is_empty() { "." } else { path }.to_owned());
    };
    let mut folders = vec![(root.to_path_buf(), String::new(), 0)];
    while let Some((folder, prefix, depth)) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(kind = %error.kind(), "a folder could not be searched for bases");
                unlooked(&prefix);
                continue;
            }
        };
        for entry in entries {
            let Ok((entry, kind)) = entry.and_then(|entry| entry.file_type().map(|kind| (entry, kind))) else {
                unlooked(&prefix);
                continue;
            };
            let name = entry.file_name();
            let hidden = name.as_encoded_bytes().starts_with(b".");
            if kind.is_dir() && hidden {
                continue;
            }
            let Some(text) = name.to_str() else {
                let lossy = name.to_string_lossy();
                if kind.is_dir() || (kind.is_file() && (has_extension(&lossy, "base") || has_extension(&lossy, "md"))) {
                    unlooked(&format!("{prefix}{lossy}"));
                }
                continue;
            };
            let relative = format!("{prefix}{text}");
            if kind.is_dir() {
                if depth < MAX_DEPTH {
                    folders.push((entry.path(), format!("{relative}/"), depth + 1));
                } else {
                    unlooked(&relative);
                }
            } else if kind.is_file() {
                found.push(relative);
            }
        }
    }
    Search {
        files: found,
        unsearched,
    }
}

#[cfg(test)]
#[path = "discovery_test.rs"]
mod tests;
