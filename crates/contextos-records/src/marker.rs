//! Which base each primary database belongs to, told beside the database in a small file of its own, so that it can be
//! known without opening, or even having, the database.

use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use crate::identity::FOLDER;
use crate::{DatabaseId, HostFiles, PlacesFiles, RecordsError};

/// What one marker says.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PrimaryMarker {
    pub id: DatabaseId,
    /// The vault-relative path of the `.base` file that owns the database.
    pub base: String,
}

/// The extension of a marker, `<id>.primary`, beside the database `<id>` in the records folder.
const EXTENSION: &str = "primary";
/// Longer than any marker: a vault path is far shorter than this.
const LONGEST: u64 = 4096;

/// Marks the database with `id` as the primary database of the `.base` file at `base`, in place of any earlier mark.
/// The mark is on the disk when this returns. Marking the same base again writes nothing. The caller holds the vault's
/// write lock.
///
/// # Errors
///
/// Returns [`RecordsError::InvalidMarker`] when `base` is not the vault-relative path of a `.base` file, and
/// [`RecordsError::Marker`] when the marker cannot be written.
pub fn mark_primary(state_directory: &Path, id: &DatabaseId, base: &str) -> Result<(), RecordsError> {
    mark_with(&HostFiles, state_directory, id, base)
}

fn mark_with(files: &dyn PlacesFiles, state_directory: &Path, id: &DatabaseId, base: &str) -> Result<(), RecordsError> {
    let folder = state_directory.join(FOLDER);
    let marker = folder.join(format!("{}.{EXTENSION}", id.as_ref()));
    if !names_a_base(base) || base.len() as u64 > LONGEST {
        return Err(invalid(&marker));
    }
    if read(&marker).is_ok_and(|held| held == base.as_bytes()) {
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
        file.write_all(base.as_bytes())?;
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
/// when a marker is not named for a database or does not hold the path of a `.base` file. None is passed over.
pub fn primaries(state_directory: &Path) -> Result<Vec<PrimaryMarker>, RecordsError> {
    let mut markers = Vec::new();
    for path in marker_files(state_directory)? {
        let id = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| DatabaseId::try_from(stem).ok())
            .ok_or_else(|| invalid(&path))?;
        let held = read(&path).map_err(|source| failed(&path, source))?;
        let base = String::from_utf8(held)
            .ok()
            .filter(|base| base.len() as u64 <= LONGEST && names_a_base(base))
            .ok_or_else(|| invalid(&path))?;
        markers.push(PrimaryMarker { id, base });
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

/// Whether the text is the vault-relative path of a `.base` file, with `/` separators.
fn names_a_base(text: &str) -> bool {
    Path::new(text).extension().is_some_and(|extension| extension == "base")
        && !text.contains('\\')
        && !text.chars().any(char::is_control)
        && text.split('/').all(|part| !matches!(part, "" | "." | ".."))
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
