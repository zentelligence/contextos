//! Which base each primary database belongs to, and which folder its records are in, told beside the database in a
//! small file of its own, so that both can be known without opening, or even having, the database.
//!
//! A marker is three lines of text, each ending in a newline, and nothing else:
//!
//! ```text
//! base: memory/reading.base
//! folder: memory/reading
//! subfolders: true
//! ```

use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use crate::identity::FOLDER;
use crate::{DatabaseId, HostFiles, Owner, PlacesFiles, RecordsError};

/// What one marker says.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PrimaryMarker {
    pub id: DatabaseId,
    /// The `.base` file that owns the database, and its records folder.
    pub owner: Owner,
}

/// The extension of a marker, `<id>.primary`, beside the database `<id>` in the records folder.
const EXTENSION: &str = "primary";
/// Longer than any marker: it holds two vault paths, each far shorter than half of this.
const LONGEST: u64 = 8192;

/// What each line of a marker starts with, in order.
const LINES: [&str; 3] = ["base: ", "folder: ", "subfolders: "];

/// Marks the database with `id` as the primary database of `owner`, in place of any earlier mark. The mark is on the
/// disk when this returns. Marking the same owner again writes nothing. The caller holds the vault's write lock.
///
/// # Errors
///
/// Returns [`RecordsError::InvalidMarker`] when the owner's base is not the vault-relative path of a `.base` file or
/// its folder is not a vault-relative folder, and [`RecordsError::Marker`] when the marker cannot be written.
pub fn mark_primary(state_directory: &Path, id: &DatabaseId, owner: &Owner) -> Result<(), RecordsError> {
    mark_with(&HostFiles, state_directory, id, owner)
}

fn mark_with(
    files: &dyn PlacesFiles,
    state_directory: &Path,
    id: &DatabaseId,
    owner: &Owner,
) -> Result<(), RecordsError> {
    let folder = state_directory.join(FOLDER);
    let marker = marker_of(state_directory, id);
    let subfolders = owner.includes_subfolders.to_string();
    let [base_line, folder_line, subfolders_line] = LINES;
    let text = format!(
        "{base_line}{}\n{folder_line}{}\n{subfolders_line}{subfolders}\n",
        owner.base, owner.folder
    );
    if !names_a_base(&owner.base) || !names_a_folder(&owner.folder) || text.len() as u64 > LONGEST {
        return Err(invalid(&marker));
    }
    if read(&marker).is_ok_and(|held| held == text.as_bytes()) {
        return Ok(());
    }
    let write = || {
        let new_folder = !folder.try_exists()?;
        std::fs::create_dir_all(&folder)?;
        let unfinished = marker.with_extension("primary.new");
        match std::fs::remove_file(&unfinished) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let mut file = OpenOptions::new().write(true).create_new(true).open(&unfinished)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        files.rename(&unfinished, &marker)?;
        files.settle(&folder)?;
        if new_folder {
            files.settle(state_directory)?;
        }
        Ok(())
    };
    write().map_err(|source| failed(&marker, source))
}

/// Removes the marker of the database with `id`, if there is one. Only for a database known to hold no more than a
/// copy of its base's notes. The caller holds the vault's write lock.
///
/// # Errors
///
/// Returns [`RecordsError::Marker`] when the marker cannot be removed.
pub fn unmark(state_directory: &Path, id: &DatabaseId) -> Result<(), RecordsError> {
    let marker = marker_of(state_directory, id);
    let removed = match std::fs::remove_file(&marker) {
        Ok(()) => HostFiles.settle(&state_directory.join(FOLDER)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    };
    removed.map_err(|source| failed(&marker, source))
}

fn marker_of(state_directory: &Path, id: &DatabaseId) -> PathBuf {
    state_directory
        .join(FOLDER)
        .join(format!("{}.{EXTENSION}", id.as_ref()))
}

/// Returns the file of every marker in the state directory, in order, none when it has never held a records folder. A
/// marker is only ever replaced whole, so one whose file has not changed says what it said.
///
/// # Errors
///
/// Returns [`RecordsError::Marker`] when the folder cannot be read.
pub fn marker_files(state_directory: &Path) -> Result<Vec<PathBuf>, RecordsError> {
    let folder = state_directory.join(FOLDER);
    let entries = match std::fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(failed(&folder, source)),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry.map_err(|source| failed(&folder, source))?.path();
        if path.extension().is_some_and(|extension| extension == EXTENSION) {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// Returns every marker in the state directory, in id order, none when it has never held a records folder.
///
/// # Errors
///
/// Returns [`RecordsError::Marker`] when the folder or a marker cannot be read, and [`RecordsError::InvalidMarker`]
/// when a marker is not named for a database or does not hold an owner as [`mark_primary`] writes one. None is passed
/// over.
pub fn primaries(state_directory: &Path) -> Result<Vec<PrimaryMarker>, RecordsError> {
    let mut markers = Vec::new();
    for path in marker_files(state_directory)? {
        let id = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| DatabaseId::try_from(stem).ok())
            .ok_or_else(|| invalid(&path))?;
        let held = read(&path).map_err(|source| failed(&path, source))?;
        let owner = String::from_utf8(held)
            .ok()
            .filter(|text| text.len() as u64 <= LONGEST)
            .and_then(|text| owner_of(&text))
            .ok_or_else(|| invalid(&path))?;
        markers.push(PrimaryMarker { id, owner });
    }
    markers.sort_by(|one, other| one.id.cmp(&other.id));
    Ok(markers)
}

/// What a marker holds, up to one byte more than any may. Only an ordinary file is opened, as a pipe would be waited
/// on.
fn read(marker: &Path) -> io::Result<Vec<u8>> {
    if !std::fs::metadata(marker)?.is_file() {
        return Err(io::Error::other("a record marker is not a file"));
    }
    let mut held = Vec::new();
    File::open(marker)?.take(LONGEST + 1).read_to_end(&mut held)?;
    Ok(held)
}

/// The owner a marker's text holds, when it is exactly as one is written.
fn owner_of(text: &str) -> Option<Owner> {
    let mut lines = text.strip_suffix('\n')?.split('\n');
    let [base, folder, subfolders] = LINES.map(|key| lines.next()?.strip_prefix(key));
    let (base, folder) = (base?, folder?);
    let includes_subfolders = subfolders?.parse().ok()?;
    let whole = lines.next().is_none() && names_a_base(base) && names_a_folder(folder);
    whole.then(|| Owner {
        base: base.to_owned(),
        folder: folder.to_owned(),
        includes_subfolders,
    })
}

/// Whether the text is the vault-relative path of a `.base` file, with `/` separators.
fn names_a_base(text: &str) -> bool {
    Path::new(text).extension().is_some_and(|extension| extension == "base") && !text.is_empty() && names_a_folder(text)
}

/// Whether the text is a vault-relative path with `/` separators, the vault's root being empty.
fn names_a_folder(text: &str) -> bool {
    !text.contains('\\')
        && !text.chars().any(char::is_control)
        && (text.is_empty() || text.split('/').all(|part| !matches!(part, "" | "." | "..")))
}

fn invalid(marker: &Path) -> RecordsError {
    RecordsError::InvalidMarker { marker: named(marker) }
}

fn failed(marker: &Path, source: io::Error) -> RecordsError {
    RecordsError::Marker {
        marker: named(marker),
        source,
    }
}

/// The file's own name, which says enough without the host path it sits at.
fn named(marker: &Path) -> String {
    marker
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

#[cfg(test)]
#[path = "marker_test.rs"]
mod tests;
