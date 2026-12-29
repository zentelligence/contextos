//! Reading the notes of a base and judging which of them a database can hold as they are. Nothing here writes.
//!
//! A base's notes are the files its records would have were SQLite its primary store: every `.md` path its folder
//! holds but indexes, sidecars, and the records of a narrower base. Every one is read and parsed each time, so what a
//! note holds is judged from the note and never from when its file last changed.

use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::path::Path;

use contextos_core::{Clock, ContentHash, VaultRootId};
use contextos_fs::NoteFile;
use contextos_records::Record;
use serde_json::Value;
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use super::catalogue::{Catalogue, Concern};
use super::declaration::{Declaration, Folder, SqliteBase};
use super::error::{RecordIssue, Unfit};
use super::note::{CheckedRecord, SubmittedNote};
use super::{VaultRecords, record_name};

/// The most folders below a base's own that are entered.
const MAX_DEPTH: usize = 64;

/// A note a database can hold.
pub(super) struct FitNote {
    pub(super) record: Record,
    /// The hash of the note's own bytes.
    pub(super) source: ContentHash,
    pub(super) created: OffsetDateTime,
    pub(super) modified: OffsetDateTime,
}

/// A base's notes, each either fit to be held or named with why not.
pub(super) struct Scanned {
    pub(super) fit: Vec<FitNote>,
    pub(super) unfit: Unfit,
}

/// A base, by its `.base` file, and the folder its notes are in.
#[derive(Clone, Copy)]
pub(super) struct Place<'a> {
    pub(super) base: &'a str,
    pub(super) folder: &'a Folder,
}

impl<'a> From<&'a SqliteBase> for Place<'a> {
    fn from(value: &'a SqliteBase) -> Self {
        Self {
            base: &value.base,
            folder: &value.folder,
        }
    }
}

/// Something found in a base's folder that bears on its records.
struct Found {
    path: String,
    /// Why it cannot be read as a note at all.
    unusable: Option<&'static str>,
}

impl VaultRecords {
    /// Whether the base's folder holds anything that would have to be one of its records.
    pub(super) fn has_notes(&self, root: VaultRootId, base: &SqliteBase) -> bool {
        !matches!(
            self.visit_notes(root, base, &mut |_| ControlFlow::Break(())),
            Ok(ControlFlow::Continue(()))
        )
    }

    /// Reads and judges every note of the base.
    pub(super) fn scan(&self, root: VaultRootId, base: &SqliteBase) -> Result<Scanned, RecordIssue> {
        let mut found = Vec::new();
        // The visitor never stops the walk.
        let _ = self.visit_notes(root, base, &mut |note| {
            found.push(note);
            ControlFlow::Continue(())
        })?;
        found.sort_by(|first, second| first.path.cmp(&second.path));
        let mut fit = Vec::new();
        let mut unfit = BTreeMap::new();
        for Found { path, unusable } in found {
            let judged = match unusable {
                Some(reason) => Err(reason.to_owned()),
                None => self.judge(root, base, &path),
            };
            match judged {
                Ok(note) => fit.push(note),
                Err(reason) => {
                    unfit.insert(path, reason);
                }
            }
        }
        // The database compares paths and ids without regard to case, so it could hold only one of two that differ in
        // nothing else, and which was meant cannot be told.
        for (reason, key) in [
            (
                "its path differs only in case from that of",
                path_of as fn(&FitNote) -> &str,
            ),
            ("it has the same id as", id_of),
        ] {
            let mut holders: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for note in &fit {
                holders
                    .entry(key(note).to_ascii_lowercase())
                    .or_default()
                    .push(note.record.path.clone());
            }
            for paths in holders.values().filter(|paths| paths.len() > 1) {
                for path in paths {
                    let other = paths.iter().find(|other| *other != path).map_or("", String::as_str);
                    unfit.insert(path.clone(), format!("{reason} {other}"));
                }
            }
            fit.retain(|note| !unfit.contains_key(&note.record.path));
        }
        Ok(Scanned {
            fit,
            unfit: Unfit(unfit.into_iter().collect()),
        })
    }

    fn judge(&self, root: VaultRootId, base: &SqliteBase, relative: &str) -> Result<FitNote, String> {
        let path = self
            .vault(root)
            .and_then(|(vault, _)| vault.path(relative))
            .filter(|path| path.portable_relative() == relative)
            .ok_or("its path cannot be used as a record's")?;
        let bytes = match self.files.inspect_note(&path) {
            Ok(NoteFile::Holds(bytes)) => bytes,
            Ok(NoteFile::Missing | NoteFile::Obstructed) => return Err("it is not a regular file".to_owned()),
            Err(error) => return Err(format!("it cannot be read: {}", error.code())),
        };
        let source = ContentHash::from(<[u8; 32]>::from(Sha256::digest(&bytes)));
        let text = String::from_utf8(bytes).map_err(|_| "it is not UTF-8 text")?;
        let CheckedRecord { record, .. } = CheckedRecord::try_from(SubmittedNote {
            path: relative,
            text: &text,
            columns: &base.columns,
        })
        .map_err(|issue| issue.to_string())?;
        let on_disk: &Path = (&path).into();
        let times = std::fs::metadata(on_disk).ok();
        let modified = times
            .as_ref()
            .and_then(|metadata| metadata.modified().ok())
            .map_or_else(|| self.clock.now(), OffsetDateTime::from);
        // Not every filesystem records when a file was made.
        let created = times
            .and_then(|metadata| metadata.created().ok())
            .map_or(modified, OffsetDateTime::from);
        Ok(FitNote {
            record,
            source,
            created,
            modified,
        })
    }

    /// Visits everything in the base's folder that would be one of its records, until the visitor stops.
    fn visit_notes(
        &self,
        root: VaultRootId,
        base: &SqliteBase,
        visit: &mut dyn FnMut(Found) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>, RecordIssue> {
        let (vault, mut catalogue) = self.catalogue(root)?;
        catalogue.refresh(vault, Concern::Every);
        Ok(walk(&catalogue, vault.root.path(), Place::from(base), visit))
    }
}

/// Whether the base's folder holds anything that would have to be one of its records, as the bases are known.
pub(super) fn holds_notes(catalogue: &Catalogue, root: &Path, place: Place<'_>) -> bool {
    walk(catalogue, root, place, &mut |_| ControlFlow::Break(())).is_break()
}

/// Walks the base's folder below `root`, which holds no link the walk follows.
fn walk(
    catalogue: &Catalogue,
    root: &Path,
    base: Place<'_>,
    visit: &mut dyn FnMut(Found) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let folder = &base.folder.path;
    let start = root.join(folder);
    let unusable = |path: &str, reason| Found {
        path: path.to_owned(),
        unusable: Some(reason),
    };
    match std::fs::symlink_metadata(&start) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return visit(unusable(folder, "the base's folder is a link or a file")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return ControlFlow::Continue(()),
        Err(_) => return visit(unusable(folder, "it cannot be read")),
    }
    let mut folders = vec![(start, folder.clone(), 0)];
    while let Some((directory, prefix, depth)) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            visit(unusable(&prefix, "it cannot be read"))?;
            continue;
        };
        for entry in entries {
            let Ok((entry, kind)) = entry.and_then(|entry| entry.file_type().map(|kind| (entry, kind))) else {
                visit(unusable(&prefix, "it cannot be read"))?;
                continue;
            };
            let Ok(name) = entry.file_name().into_string() else {
                let name = entry.file_name().to_string_lossy().into_owned();
                visit(unusable(&format!("{prefix}/{name}"), "its name is not UTF-8"))?;
                continue;
            };
            let path = format!("{prefix}/{name}");
            if kind.is_dir() {
                if base.folder.includes_subfolders && !name.starts_with('.') {
                    if depth < MAX_DEPTH {
                        folders.push((entry.path(), path, depth + 1));
                    } else {
                        visit(unusable(&path, "it is nested too deeply to be read"))?;
                    }
                }
            } else if kind.is_symlink() && base.folder.includes_subfolders && entry.path().is_dir() {
                visit(unusable(
                    &path,
                    "it is a link to a folder, whose notes cannot be records",
                ))?;
            } else if record_name(&path) && belongs(catalogue, root, base, &path) {
                let link = (!kind.is_file()).then_some("it is a link or a special file");
                visit(Found { path, unusable: link })?;
            }
        }
    }
    ControlFlow::Continue(())
}

/// Whether the `.md` path is the base's own: not a base's sidecar, and not among the records of a narrower base.
fn belongs(catalogue: &Catalogue, root: &Path, base: Place<'_>, path: &str) -> bool {
    !catalogue.is_sidecar(path)
        && !root.join(path).with_extension("base").is_file()
        && !catalogue.bases().any(|(name, declared)| {
            name != base.base
                && !declared.copy
                && !matches!(declared.declaration, Declaration::Notes | Declaration::Copied(_))
                && declared
                    .folder
                    .as_ref()
                    .is_some_and(|folder| folder.holds(path) && folder.path.len() >= base.folder.path.len())
        })
}

fn path_of(note: &FitNote) -> &str {
    &note.record.path
}

fn id_of(note: &FitNote) -> &str {
    note.record
        .frontmatter
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
}
