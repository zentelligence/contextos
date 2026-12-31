use std::cmp::Ordering;
use std::collections::{BTreeSet, HashSet};
use std::fs::{self, Metadata};
use std::io::Read;
use std::path::Path;

use contextos_core::{FolderContents, LeftOut, VaultPath};
use globset::{GlobBuilder, GlobMatcher};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use serde::Serialize;
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, UtcOffset};
use walkdir::WalkDir;

use crate::record_read::RecordFailure;
use crate::record_view::{RecordsBelow, merged};
use crate::regular_file::{is_not_regular_file, open_regular_file};
use crate::{ContentHash, Filesystem, FsError};

/// Filesystem entry kind used by list, tree, and info results.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    File,
    #[serde(rename = "dir")]
    Directory,
}

/// One direct child of a listed directory.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DirectoryEntry {
    pub name: String,
    pub kind: EntryKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified: Option<OffsetDateTime>,
}

/// Structured and host-readable directory result.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DirectoryListing {
    pub entries: Vec<DirectoryEntry>,
    pub rendered: String,
    /// Each base in or below the folder whose records cannot be read, and so may be missing from the entries.
    #[serde(skip)]
    pub left_out: Vec<LeftOut>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListDirectoryRequest {
    pub path: VaultPath,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SortBy {
    Name,
    Size,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListDirectoryWithSizesRequest {
    pub path: VaultPath,
    pub sort_by: SortBy,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirectoryTreeRequest {
    pub path: VaultPath,
    pub exclude_patterns: Vec<String>,
    pub max_depth: usize,
}

/// Recursive directory node serialised with the MCP catalogue's `type` field.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct TreeNode {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: EntryKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<Self>>,
    /// At the root of a tree, each base in or below it whose records cannot be read, and so may be missing from it.
    #[serde(skip)]
    pub left_out: Vec<LeftOut>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SearchFilesRequest {
    pub path: VaultPath,
    pub pattern: String,
    pub exclude_patterns: Vec<String>,
    pub max_results: usize,
}

/// The paths a search found, with each base whose records could not be among them.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FoundPaths {
    pub paths: Vec<String>,
    pub left_out: Vec<LeftOut>,
}

/// Request for every regular file under a directory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListFilesRequest {
    pub path: VaultPath,
    /// The most files the listing may hold. A vault with more fails the request; it is never truncated.
    pub max_files: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileInfoRequest {
    pub path: VaultPath,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct FileInfo {
    pub path: String,
    pub kind: EntryKind,
    pub size: u64,
    pub created: Option<OffsetDateTime>,
    pub modified: Option<OffsetDateTime>,
    pub accessed: Option<OffsetDateTime>,
    pub readonly: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<ContentHash>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct AllowedDirectory {
    /// This vault's configured or default-derived name, used to
    /// address it as `{name}://{relative-path}`.
    pub name: String,
    pub path: String,
    pub managed: bool,
}

impl Filesystem {
    /// Lists direct children sorted by name.
    ///
    /// # Errors
    ///
    /// Returns a typed error for unauthorised, missing, non-directory, or
    /// unreadable paths.
    pub fn list_directory(&self, request: &ListDirectoryRequest) -> Result<DirectoryListing, FsError> {
        self.authorise(&request.path)?;
        let (entries, left_out) = self.listed_entries(&request.path, false)?;
        let entries = self.shown(&request.path, entries)?;
        Ok(DirectoryListing {
            rendered: render_entries(&entries, false),
            entries,
            left_out,
        })
    }

    /// Those of the direct children of the folder `path` that its vault does not hide from listings.
    pub(crate) fn shown(&self, path: &VaultPath, entries: Vec<DirectoryEntry>) -> Result<Vec<DirectoryEntry>, FsError> {
        let excludes = exclusion_matcher(path.into(), self.hidden(path)?, &[])?;
        Ok(entries
            .into_iter()
            .filter(|entry| !is_excluded(&excludes, Path::new(&entry.name), entry.kind == EntryKind::Directory))
            .collect())
    }

    /// The direct children of the folder `path`, already authorised, on disk and among `contents`.
    pub(crate) fn entries_with(
        &self,
        path: &VaultPath,
        contents: &FolderContents,
        include_sizes: bool,
    ) -> Result<Vec<DirectoryEntry>, FsError> {
        let absolute: &Path = path.into();
        let has_records = !contents.records.is_empty() || !contents.folders.is_empty();
        // A folder that exists only for its records has nothing on disk to read.
        if has_records && matches!(absolute.try_exists(), Ok(false)) {
            let mut entries = merged(Vec::new(), contents, include_sizes);
            entries.sort_by(listing_order);
            return Ok(entries);
        }
        if !absolute.is_dir() {
            self.refuse_record_as_folder(path)?;
        }
        let disk = directory_entries(absolute, include_sizes)?;
        if !has_records {
            return Ok(disk);
        }
        let mut entries = merged(disk, contents, include_sizes);
        entries.sort_by(listing_order);
        Ok(entries)
    }

    /// Lists children with sizes and the requested ordering.
    ///
    /// # Errors
    ///
    /// Returns a typed error for unauthorised, missing, non-directory, or
    /// unreadable paths.
    pub fn list_directory_with_sizes(
        &self,
        request: &ListDirectoryWithSizesRequest,
    ) -> Result<DirectoryListing, FsError> {
        let path = self.authorise(&request.path)?;
        let (entries, left_out) = self.listed_entries(&request.path, true)?;
        let hidden = self.hidden(&request.path)?;
        let excludes = exclusion_matcher(path, hidden, &[])?;
        let mut entries: Vec<_> = entries
            .into_iter()
            .filter(|entry| !is_excluded(&excludes, Path::new(&entry.name), entry.kind == EntryKind::Directory))
            .collect();
        if request.sort_by == SortBy::Size {
            entries.sort_by(|left, right| left.size.cmp(&right.size).then_with(|| left.name.cmp(&right.name)));
        }
        Ok(DirectoryListing {
            rendered: render_entries(&entries, true),
            entries,
            left_out,
        })
    }

    /// Builds a bounded, excluded recursive directory tree.
    ///
    /// # Errors
    ///
    /// Returns a typed error for invalid patterns or inaccessible paths.
    pub fn directory_tree(&self, request: &DirectoryTreeRequest) -> Result<TreeNode, FsError> {
        let path = self.authorise(&request.path)?;
        let records = self.folder_records(&request.path)?;
        let hidden = self.hidden(&request.path)?;
        let excludes = exclusion_matcher(path, hidden, &request.exclude_patterns)?;
        let left_out = records.left_out().to_vec();
        let walk = TreeWalk {
            root: path,
            max_depth: request.max_depth,
            excludes,
            records,
        };
        Ok(TreeNode {
            left_out,
            ..walk.node(path, 0)?
        })
    }

    /// Finds paths by a case-insensitive glob while respecting exclusions.
    ///
    /// # Errors
    ///
    /// Returns a typed error for invalid patterns or inaccessible paths.
    pub fn search_files(&self, request: &SearchFilesRequest) -> Result<Vec<String>, FsError> {
        Ok(self.find_paths(request)?.paths)
    }

    /// As [`Filesystem::search_files`], saying also which bases' records could not be searched.
    ///
    /// # Errors
    ///
    /// As [`Filesystem::search_files`].
    pub fn find_paths(&self, request: &SearchFilesRequest) -> Result<FoundPaths, FsError> {
        self.authorise(&request.path)?;
        let records = self.folder_records(&request.path)?;
        Ok(FoundPaths {
            paths: self.search_among(request, &records)?,
            left_out: records.left_out().to_vec(),
        })
    }

    /// The search of [`Filesystem::search_files`] over the disk and `records`, those below the folder searched.
    pub(crate) fn search_among(
        &self,
        request: &SearchFilesRequest,
        records: &RecordsBelow,
    ) -> Result<Vec<String>, FsError> {
        let path = self.authorise(&request.path)?;
        let matcher = GlobBuilder::new(&request.pattern)
            .case_insensitive(true)
            .build()
            .map_err(|source| FsError::InvalidGlob {
                pattern: request.pattern.clone(),
                source,
            })?
            .compile_matcher();
        let hidden = self.hidden(&request.path)?;
        let excludes = exclusion_matcher(path, hidden, &request.exclude_patterns)?;
        let mut found = if records.is_empty() || path.is_dir() {
            search_walk(path, &matcher, &excludes, self.passes_over_unentered)?
        } else {
            Vec::new()
        };
        add_record_matches(&mut found, records, &matcher, &excludes);
        found.sort_by_key(|value| value.to_lowercase());
        found.truncate(request.max_results);
        Ok(found)
    }

    /// Lists every regular file under a directory as a sorted, `/`-separated path relative to it. Directories, symlinks,
    /// and paths the vault hides are omitted. This walks the whole tree, so it belongs in a scan that is run rarely
    /// and cached, never once per request.
    ///
    /// # Errors
    ///
    /// Returns a typed error for an unauthorised, missing, or unreadable directory, or when there are more files than
    /// `max_files`.
    pub fn list_files(&self, request: &ListFilesRequest) -> Result<Vec<String>, FsError> {
        let path = self.authorise(&request.path)?;
        let records = self.folder_records(&request.path)?;
        let excludes = exclusion_matcher(path, self.hidden(&request.path)?, &[])?;
        let mut files = if records.is_empty() || path.is_dir() {
            file_walk(path, request.max_files, &excludes)?
        } else {
            Vec::new()
        };
        add_record_files(&mut files, &records, &excludes);
        if files.len() > request.max_files {
            return Err(FsError::TooManyFiles {
                path: path.to_path_buf(),
                maximum: request.max_files,
            });
        }
        Ok(files)
    }

    /// Confirms `path` names an existing directory inside the vault, reading no content and listing nothing.
    ///
    /// # Errors
    ///
    /// Returns [`FsError::NotFound`] for a missing path, [`FsError::NotDirectory`] for one that is not a directory,
    /// and [`FsError::OutsideRoot`] for one outside the configured roots.
    pub fn require_directory(&self, path: &VaultPath) -> Result<(), FsError> {
        self.authorise(path)?;
        self.folder_records(path).map(|_| ())
    }

    /// Confirms `path`, already authorised, is a directory on disk or a folder records lie below, and returns the
    /// records below it.
    fn folder_records(&self, path: &VaultPath) -> Result<RecordsBelow, FsError> {
        self.refuse_record_as_folder(path)?;
        if let Some(store) = &self.records {
            store
                .check_folder(path)
                .map_err(|error| FsError::from(RecordFailure { path, error }))?;
        }
        let records = self.records_below(path)?;
        confirm_folder(path, &records)?;
        Ok(records)
    }

    /// Refuses a record, which is a file, where a folder was asked for.
    pub(crate) fn refuse_record_as_folder(&self, path: &VaultPath) -> Result<(), FsError> {
        let absolute: &Path = path.into();
        if self.record_entry(path)?.is_some() && !absolute.is_dir() {
            return Err(FsError::NotDirectory {
                path: absolute.to_path_buf(),
            });
        }
        Ok(())
    }

    /// The direct children of the folder `path`, already authorised, on disk and in the record store.
    fn listed_entries(
        &self,
        path: &VaultPath,
        include_sizes: bool,
    ) -> Result<(Vec<DirectoryEntry>, Vec<LeftOut>), FsError> {
        // Without a store the directory read checks the path itself, so nothing is inspected twice.
        if self.records.is_none() {
            return Ok((directory_entries(path.into(), include_sizes)?, Vec::new()));
        }
        // A store that can say what one folder holds is asked for that alone, so that no base elsewhere is read, and
        // its refusal of the folder is the listing's.
        if let Some(store) = &self.records
            && let Some(contents) = store
                .list_folder(path)
                .map_err(|error| FsError::from(RecordFailure { path, error }))?
        {
            let entries = self.entries_with(path, &contents, include_sizes)?;
            return Ok((entries, contents.left_out));
        }
        let records = self.folder_records(path)?;
        let entries = entries_at(path.into(), &records, "", include_sizes)?;
        Ok((entries, records.left_out().to_vec()))
    }

    /// Whether `path` names an existing regular file inside the vault. A directory and a missing path are not files.
    /// This reads no content and computes no hash, so it is cheap enough to ask
    /// once per candidate path.
    ///
    /// # Errors
    ///
    /// Returns a typed error when the path's metadata exists but cannot be read.
    pub fn is_file(&self, path: &VaultPath) -> Result<bool, FsError> {
        let absolute: &Path = path.into();
        if !self.roots.authorises(path) {
            return Ok(false);
        }
        if self.record_entry(path)?.is_some() {
            return Ok(true);
        }
        match absolute.metadata() {
            Ok(metadata) => Ok(metadata.is_file()),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(FsError::ReadMetadata {
                path: absolute.to_path_buf(),
                source,
            }),
        }
    }

    /// Returns metadata and a content hash for bounded regular files.
    ///
    /// # Errors
    ///
    /// Returns a typed error for an unauthorised, missing, or unreadable path.
    pub fn file_info(&self, request: &FileInfoRequest) -> Result<FileInfo, FsError> {
        let path = self.authorise(&request.path)?;
        if let Some(record) = self.record_entry(&request.path)? {
            let maximum = self.limits(&request.path)?.max_read_bytes;
            return Ok(FileInfo {
                path: request.path.portable_relative(),
                kind: EntryKind::File,
                size: record.size,
                // A file's times are in UTC, so a record's are given so too.
                created: Some(record.created.to_offset(UtcOffset::UTC)),
                modified: Some(record.modified.to_offset(UtcOffset::UTC)),
                accessed: None,
                readonly: false,
                content_hash: (record.size <= maximum).then_some(record.content_hash),
            });
        }
        if self.is_record_folder(&request.path)? {
            return Ok(FileInfo {
                path: request.path.portable_relative(),
                kind: EntryKind::Directory,
                size: 0,
                created: None,
                modified: None,
                accessed: None,
                readonly: false,
                content_hash: None,
            });
        }
        let file_metadata = metadata(path)?;
        let kind = if file_metadata.is_dir() {
            EntryKind::Directory
        } else {
            EntryKind::File
        };
        let limits = self.limits(&request.path)?;
        let content_hash = if file_metadata.is_file() && file_metadata.len() <= limits.max_read_bytes {
            Some(hash_file(path)?)
        } else {
            None
        };
        Ok(FileInfo {
            path: request.path.portable_relative(),
            kind,
            size: file_metadata.len(),
            created: file_metadata.created().ok().map(OffsetDateTime::from),
            modified: file_metadata.modified().ok().map(OffsetDateTime::from),
            accessed: file_metadata.accessed().ok().map(OffsetDateTime::from),
            readonly: file_metadata.permissions().readonly(),
            content_hash,
        })
    }

    /// Lists the trusted roots used to validate all filesystem operations.
    #[must_use]
    pub fn list_allowed_directories(&self) -> Vec<AllowedDirectory> {
        (&self.roots)
            .into_iter()
            .map(|root| AllowedDirectory {
                name: root.name().to_owned(),
                path: root.path().to_string_lossy().into_owned(),
                managed: root.managed(),
            })
            .collect()
    }

    pub(crate) fn authorise<'a>(&self, vault_path: &'a VaultPath) -> Result<&'a Path, FsError> {
        let path: &Path = vault_path.into();
        if self.roots.authorises(vault_path) {
            Ok(path)
        } else {
            Err(FsError::OutsideRoot {
                path: path.to_path_buf(),
            })
        }
    }
}

fn metadata(path: &Path) -> Result<Metadata, FsError> {
    match path.metadata() {
        Ok(value) => Ok(value),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Err(FsError::NotFound {
            path: path.to_path_buf(),
        }),
        Err(source) => Err(FsError::ReadMetadata {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn ensure_directory(path: &Path) -> Result<(), FsError> {
    if metadata(path)?.is_dir() {
        Ok(())
    } else {
        Err(FsError::NotDirectory {
            path: path.to_path_buf(),
        })
    }
}

fn directory_entries(path: &Path, include_sizes: bool) -> Result<Vec<DirectoryEntry>, FsError> {
    ensure_directory(path)?;
    let reader = fs::read_dir(path).map_err(|source| FsError::ReadDirectory {
        path: path.to_path_buf(),
        source,
    })?;
    let mut entries = Vec::new();
    for item in reader {
        let item = item.map_err(|source| FsError::ReadDirectoryEntry {
            path: path.to_path_buf(),
            source,
        })?;
        let item_metadata = item.metadata().map_err(|source| FsError::ReadMetadata {
            path: item.path(),
            source,
        })?;
        entries.push(DirectoryEntry {
            name: item.file_name().to_string_lossy().into_owned(),
            kind: if item_metadata.is_dir() {
                EntryKind::Directory
            } else {
                EntryKind::File
            },
            size: include_sizes.then_some(item_metadata.len()),
            modified: item_metadata.modified().ok().map(OffsetDateTime::from),
        });
    }
    entries.sort_by(listing_order);
    Ok(entries)
}

/// Confirms `path` is a directory on disk, unless `records` lie below it and nothing is on disk there.
pub(crate) fn confirm_folder(path: &VaultPath, records: &RecordsBelow) -> Result<(), FsError> {
    let absolute: &Path = path.into();
    if records.is_empty() || !matches!(absolute.try_exists(), Ok(false)) {
        ensure_directory(absolute)?;
    }
    Ok(())
}

/// Directories before files, each by name.
fn listing_order(left: &DirectoryEntry, right: &DirectoryEntry) -> Ordering {
    match (left.kind, right.kind) {
        (EntryKind::Directory, EntryKind::File) => Ordering::Less,
        (EntryKind::File, EntryKind::Directory) => Ordering::Greater,
        _ => left.name.cmp(&right.name),
    }
}

/// The direct children of `directory`, which lies at `relative` within the folder `records` were listed below. A
/// folder that exists only for its records has nothing on disk to read.
fn entries_at(
    directory: &Path,
    records: &RecordsBelow,
    relative: &str,
    include_sizes: bool,
) -> Result<Vec<DirectoryEntry>, FsError> {
    if records.is_empty() {
        return directory_entries(directory, include_sizes);
    }
    let disk = if records.holds_folder(relative) && matches!(directory.try_exists(), Ok(false)) {
        Vec::new()
    } else {
        directory_entries(directory, include_sizes)?
    };
    let mut entries = records.merge(relative, disk, include_sizes);
    entries.sort_by(listing_order);
    Ok(entries)
}

fn render_entries(entries: &[DirectoryEntry], include_sizes: bool) -> String {
    entries
        .iter()
        .map(|entry| {
            let marker = if entry.kind == EntryKind::Directory {
                "[DIR]"
            } else {
                "[FILE]"
            };
            match (include_sizes, entry.size) {
                (true, Some(size)) => format!("{marker} {} ({size} B)", entry.name),
                _ => format!("{marker} {}", entry.name),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Vault-substrate patterns hidden from every enumeration surface by
/// default: a vault operator's own `hidden`
/// configuration is layered on top of, never instead of, this baseline.
/// Governs omission from listings only; a direct, explicit-path read is
/// never affected.
#[must_use]
pub fn default_hidden_patterns() -> Vec<String> {
    [".git/", ".git/**", ".contextos/", ".contextos/**"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// What a vault hides from every enumeration surface, as its `hidden` patterns say. The listing tools and the link
/// graph's listing of the vault's files decide with this one matcher, so a link never reaches a file every tool hides.
pub struct HiddenPaths {
    matcher: Gitignore,
}

/// The patterns to hide, and the vault root they are relative to.
pub struct HiddenPathsInput<'a> {
    pub root: &'a Path,
    pub patterns: &'a [String],
}

impl TryFrom<HiddenPathsInput<'_>> for HiddenPaths {
    type Error = FsError;

    fn try_from(value: HiddenPathsInput<'_>) -> Result<Self, Self::Error> {
        Ok(Self {
            matcher: exclusion_matcher(value.root, value.patterns, &[])?,
        })
    }
}

impl HiddenPaths {
    /// Whether the vault hides `relative`, a forward-slash path from the vault root, or a folder it sits in.
    #[must_use]
    pub fn hides(&self, relative: &str, is_directory: bool) -> bool {
        is_excluded(&self.matcher, Path::new(relative), is_directory)
    }
}

pub(crate) fn exclusion_matcher(root: &Path, hidden: &[String], patterns: &[String]) -> Result<Gitignore, FsError> {
    let mut builder = GitignoreBuilder::new(root);
    for fixed in hidden {
        builder
            .add_line(None, fixed)
            .map_err(|source| FsError::InvalidExclude {
                pattern: fixed.clone(),
                source,
            })?;
    }
    for pattern in patterns {
        builder
            .add_line(None, pattern)
            .map_err(|source| FsError::InvalidExclude {
                pattern: pattern.clone(),
                source,
            })?;
    }
    builder.build().map_err(|source| FsError::InvalidExclude {
        pattern: patterns.join(", "),
        source,
    })
}

pub(crate) fn is_excluded(excludes: &Gitignore, relative: &Path, is_directory: bool) -> bool {
    let direct = excludes.matched_path_or_any_parents(relative, is_directory).is_ignore();
    direct
        || (is_directory
            && excludes
                .matched_path_or_any_parents(relative.join("__contextos_descendant__"), false)
                .is_ignore())
}

/// One tree request's fixed inputs.
struct TreeWalk<'a> {
    root: &'a Path,
    max_depth: usize,
    excludes: Gitignore,
    records: RecordsBelow,
}

impl TreeWalk<'_> {
    fn node(&self, current: &Path, depth: usize) -> Result<TreeNode, FsError> {
        // What a record here would be known by, composed only where there are records to look it up among.
        let relative = if self.records.is_empty() {
            String::new()
        } else {
            current
                .strip_prefix(self.root)
                .map(forward_slash_display)
                .map_err(|source| FsError::PrefixMismatch {
                    path: current.to_path_buf(),
                    source,
                })?
        };
        let record_folder = self.records.holds_folder(&relative) && matches!(current.try_exists(), Ok(false));
        let kind = if self.records.file(&relative).is_some() && !current.is_dir() {
            EntryKind::File
        } else if record_folder || metadata(current)?.is_dir() {
            EntryKind::Directory
        } else {
            EntryKind::File
        };
        let name = current.file_name().map_or_else(
            || current.to_string_lossy().into_owned(),
            |value| value.to_string_lossy().into_owned(),
        );
        let children = if kind == EntryKind::Directory && depth < self.max_depth {
            let mut nodes = Vec::new();
            for entry in entries_at(current, &self.records, &relative, false)? {
                let child = current.join(&entry.name);
                let relative = child
                    .strip_prefix(self.root)
                    .map_err(|source| FsError::PrefixMismatch {
                        path: child.clone(),
                        source,
                    })?;
                if !is_excluded(&self.excludes, relative, entry.kind == EntryKind::Directory) {
                    nodes.push(self.node(&child, depth + 1)?);
                }
            }
            Some(nodes)
        } else {
            None
        };
        Ok(TreeNode {
            name,
            kind,
            children,
            left_out: Vec::new(),
        })
    }
}

/// Adds the records, and the folders above them, that match and are not already among `found`.
fn add_record_matches(found: &mut Vec<String>, records: &RecordsBelow, matcher: &GlobMatcher, excludes: &Gitignore) {
    if records.is_empty() {
        return;
    }
    let held: HashSet<&str> = found.iter().map(String::as_str).collect();
    let files = records.files().map(|(path, _)| (path, false));
    let folders = records.folders().into_iter().map(|path| (path, true));
    let added: Vec<String> = files
        .chain(folders)
        .filter(|(path, is_directory)| {
            !held.contains(path) && !is_excluded(excludes, Path::new(path), *is_directory) && matcher.is_match(path)
        })
        .map(|(path, _)| path.to_owned())
        .collect();
    found.extend(added);
}

/// Adds the records that are not already among `files`, keeping the whole sorted.
fn add_record_files(files: &mut Vec<String>, records: &RecordsBelow, excludes: &Gitignore) {
    if records.is_empty() {
        return;
    }
    let mut all: BTreeSet<String> = std::mem::take(files).into_iter().collect();
    all.extend(
        records
            .files()
            .filter(|(path, _)| !is_excluded(excludes, Path::new(path), false))
            .map(|(path, _)| path.to_owned()),
    );
    files.extend(all);
}

#[cfg(test)]
thread_local! {
    /// How many relative paths this thread has composed, for tests of what a walk costs.
    static COMPOSED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Renders a relative path using forward slashes regardless of platform,
/// matching this vault's documented relative-path convention: `to_string_
/// lossy` alone would leak the native separator (`\` on Windows), which a
/// caller comparing or storing these strings across platforms must not see.
pub(crate) fn forward_slash_display(relative: &Path) -> String {
    #[cfg(test)]
    COMPOSED.set(COMPOSED.get() + 1);
    relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn search_walk(
    root: &Path,
    matcher: &GlobMatcher,
    excludes: &Gitignore,
    passes_over_unentered: bool,
) -> Result<Vec<String>, FsError> {
    let mut found_paths = Vec::new();
    let mut walker = WalkDir::new(root).follow_links(false).into_iter();
    while let Some(entry) = walker.next() {
        let entry = match entry {
            Ok(entry) if entry.depth() == 0 => continue,
            Ok(entry) => entry,
            Err(source) if passes_over_unentered && is_unseen(&source) => continue,
            Err(source) => {
                return Err(FsError::WalkDirectory {
                    path: root.to_path_buf(),
                    source,
                });
            }
        };
        let relative = entry
            .path()
            .strip_prefix(root)
            .map_err(|source| FsError::PrefixMismatch {
                path: entry.path().to_path_buf(),
                source,
            })?;
        if is_excluded(excludes, relative, entry.file_type().is_dir()) {
            // A folder nothing is read from is one whose permissions do not matter.
            if passes_over_unentered && entry.file_type().is_dir() {
                walker.skip_current_dir();
            }
            continue;
        }
        if matcher.is_match(relative) {
            found_paths.push(forward_slash_display(relative));
        }
    }
    Ok(found_paths)
}

/// Whether a walk failed only at a directory that may not be read, or an entry removed while it was under way.
fn is_unseen(failure: &walkdir::Error) -> bool {
    failure.io_error().is_some_and(|error| {
        matches!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::NotFound
        )
    })
}

fn file_walk(root: &Path, maximum: usize, excludes: &Gitignore) -> Result<Vec<String>, FsError> {
    let mut files = Vec::new();
    let mut walker = WalkDir::new(root).follow_links(false).into_iter();
    while let Some(entry) = walker.next() {
        let entry = match entry {
            Ok(entry) => entry,
            // A directory that may not be read, or an entry removed while the walk was under way, is left out of the
            // listing. It is not a reason to fail the whole vault.
            Err(source) if is_unseen(&source) => continue,
            Err(source) => {
                return Err(FsError::WalkDirectory {
                    path: root.to_path_buf(),
                    source,
                });
            }
        };
        if entry.depth() == 0 {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(root)
            .map_err(|source| FsError::PrefixMismatch {
                path: entry.path().to_path_buf(),
                source,
            })?;
        let is_directory = entry.file_type().is_dir();
        if is_excluded(excludes, relative, is_directory) {
            if is_directory {
                walker.skip_current_dir();
            }
            continue;
        }
        if entry.file_type().is_file() {
            if files.len() >= maximum {
                return Err(FsError::TooManyFiles {
                    path: root.to_path_buf(),
                    maximum,
                });
            }
            files.push(forward_slash_display(relative));
        }
    }
    files.sort();
    Ok(files)
}

pub(crate) fn hash_file(path: &Path) -> Result<ContentHash, FsError> {
    // The path may name a pipe or device, whether a caller saw a regular file there earlier or never looked (the
    // conflict check before a write does not); reading one would wait on it or never end.
    let (mut file, _) = open_regular_file(path, fs::OpenOptions::new().read(true)).map_err(|source| {
        if is_not_regular_file(&source) {
            FsError::NotFile {
                path: path.to_path_buf(),
            }
        } else {
            FsError::OpenRead {
                path: path.to_path_buf(),
                source,
            }
        }
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).map_err(|source| FsError::ReadContent {
            path: path.to_path_buf(),
            source,
        })?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(ContentHash::from(<[u8; 32]>::from(hasher.finalize())))
}

#[cfg(test)]
#[path = "discover_test.rs"]
mod tests;
