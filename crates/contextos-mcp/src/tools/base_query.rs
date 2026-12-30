//! Vault-scan orchestration for the `base_query` MCP tool
//! (`tools::obsidian::query_base`): resolves the scan root, enumerates
//! candidate notes, evaluates each against
//! `contextos_obsidian::base_query`'s pure filter evaluator, sorts and
//! limits the matches, and renders the requested representation. Kept
//! separate from `tools/obsidian.rs` so that file's tool handlers stay as
//! thin as its siblings.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use contextos_core::{
    FolderWalk, LeftOut, RecordStoreError, VaultChildInput, VaultPath, VaultPathInput, VaultRootId, VaultSet,
};
use contextos_fs::{Filesystem, FolderSearch, FsError, ReadTextRequest, SearchFilesRequest};
use contextos_obsidian::{
    QueryDefinition, QueryFormat, ScanRootHint, SortKey, compare_values, evaluate_filters, records_folder, render,
    resolve_property, resolve_row, scan_root_hint, validate_filters,
};
use contextos_search::VaultSearchService;
use serde_json::{Map, Value};

use crate::tool_error::ToolError;

use self::row::{BodyUses, CandidateSource, MatchedRow, Note, load_row};

#[path = "base_query_row.rs"]
mod row;

/// The `file.*` property name that, alone among the documented set,
/// structurally requires the link graph (backlinks cannot be derived from
/// a candidate's own content). Referenced by [`references_file_backlinks`].
const FILE_BACKLINKS_PROPERTY: &str = "file.backlinks";

/// Whether `definition` references [`FILE_BACKLINKS_PROPERTY`] anywhere a
/// row could need it: a display column, a sort key, or (via a conservative
/// substring check on the still-unparsed filter tree) a filter. Used to
/// decide, once per call rather than once per candidate, whether the link
/// graph must be resolved up front.
pub(crate) fn references_file_backlinks(definition: &QueryDefinition) -> bool {
    definition
        .columns
        .iter()
        .any(|column| column == FILE_BACKLINKS_PROPERTY)
        || definition
            .sort
            .iter()
            .any(|key| key.property == FILE_BACKLINKS_PROPERTY)
        || definition
            .filters
            .as_ref()
            .is_some_and(|filters| filters.to_string().contains(FILE_BACKLINKS_PROPERTY))
}

/// Safety cap on how many matched, filtered rows one `base_query` call
/// renders after evaluating every candidate under the scanned root.
/// Applied *after* filtering and sorting ([`run`]), never before: an
/// earlier revision capped the raw candidate list itself, in filesystem
/// enumeration order (lexicographic ascending), before either the filter
/// or the caller's own `sort` ran. Enumeration order has no relationship
/// to a query's `sort` key in general, so that earlier cap silently
/// discarded genuinely matching rows, most visibly: an ISO-date-
/// partitioned path convention (`YYYY/MM/...`) sorts oldest-first, so any
/// corpus exceeding the cap had its *newest* entries dropped before a
/// `sort: DESC` request ever saw them, no matter how small `limit` was.
/// Reaching this cap after sorting still sets `truncated` rather than
/// silently rendering only part of the match set without saying so, but
/// the rows actually rendered remain the true globally-sorted top ones.
const MAX_CANDIDATE_FILES: usize = 5_000;

/// Hard ceiling on how many candidate files one `base_query` call's raw
/// scan will enumerate, a last-resort circuit breaker against a single
/// call reading an unbounded number of files, not a normal-operation
/// limit: [`MAX_CANDIDATE_FILES`] is what actually bounds output size and
/// what a caller should expect to hit. Deliberately far above any
/// realistic vault or per-directory run-record volume so it does not
/// reintroduce [`MAX_CANDIDATE_FILES`]'s own former bug of truncating the
/// candidate set before the caller's `sort` ever runs.
const MAX_SCANNED_FILES: usize = 250_000;

const CANDIDATE_PATTERN: &str = "**/*.md";

/// The rendered outcome of one `base_query` call, ready to become
/// [`crate::tools::obsidian_types::BaseQueryToolResult`]. `diagnostics`
/// carries one `format/frontmatter` entry per candidate whose frontmatter
/// failed to parse (the row is still included, with every frontmatter-
/// backed column resolving to `null`, per [`load_row`]'s existing
/// graceful-degradation policy), surfaced so a caller sees *why* those
/// columns are empty rather than silently getting `null` with no
/// explanation.
pub(crate) struct QueryOutcome {
    pub(crate) content: String,
    pub(crate) columns: Vec<String>,
    pub(crate) matched: usize,
    pub(crate) truncated: bool,
    pub(crate) diagnostics: Vec<crate::tools::diagnostics::StructuredDiagnosticToolResult>,
    /// Why the first base left out could not be read, for a caller that must not decide anything without it.
    pub(crate) left_out: Option<RecordStoreError>,
}

/// Runs one `base_query`: resolves the scan root (narrowing it to a
/// `file.path == "..."` filter hint when present, per
/// [`scan_root_hint`]'s safety contract), enumerates markdown files,
/// evaluates each against `definition.filters`, sorts and limits the
/// matches, and renders `format`. `search` is the calling vault's
/// per-root search services (`ContextOsServer::search`); the link graph is
/// resolved from it, once, only when [`references_file_backlinks`] finds
/// `definition` actually needs it, and only for the same vault `root_id`
/// already resolves to. [`QueryOutcome::diagnostics`] carries one entry
/// per scanned candidate whose frontmatter failed to parse, see
/// [`load_row`].
///
/// # Errors
///
/// Returns a [`ToolError`] for any filesystem failure reading the vault
/// root itself, [`ToolError::SearchDisabled`] when `definition` references
/// `file.backlinks` but this vault has no search service configured, or
/// any [`contextos_obsidian::BaseQueryError`] raised while evaluating a
/// filter, sort key, or display column.
pub(crate) fn run(
    filesystem: &Filesystem,
    roots: &VaultSet,
    root_id: VaultRootId,
    definition: &QueryDefinition,
    format: QueryFormat,
    search: &[Option<Arc<VaultSearchService>>],
) -> Result<QueryOutcome, ToolError> {
    let graph = if references_file_backlinks(definition) {
        Some(
            search
                .get(usize::try_from(root_id)?)
                .cloned()
                .flatten()
                .ok_or(ToolError::SearchDisabled)?,
        )
    } else {
        None
    };
    validate_filters(definition.filters.as_ref())?;
    let Scan {
        rows: mut matched,
        diagnostics,
        truncated: scan_truncated,
        left_out,
    } = scan(
        filesystem,
        roots,
        root_id,
        definition.filters.as_ref(),
        graph.as_deref(),
        false,
        BodyUses::from(definition),
    )?;

    sort_rows(&definition.sort, &mut matched)?;
    let matched_count = matched.len();
    let truncated = scan_truncated || matched_count > MAX_CANDIDATE_FILES;
    matched.truncate(MAX_CANDIDATE_FILES);
    let limited = match definition.limit {
        Some(limit) => matched.into_iter().take(limit).collect::<Vec<_>>(),
        None => matched,
    };

    let mut rows = Vec::with_capacity(limited.len());
    for row in &limited {
        rows.push(resolve_row(
            &definition.columns,
            &row.row_context(),
            &definition.formulas,
        )?);
    }
    let content = render(&definition.columns, &rows, format);

    Ok(QueryOutcome {
        content,
        columns: definition.columns.clone(),
        matched: matched_count,
        truncated,
        diagnostics,
        left_out,
    })
}

/// Every note under the scanned root that `filters` matches, with the per-note diagnostics gathered while reading
/// them, and whether the scan reached [`MAX_SCANNED_FILES`] before enumerating everything.
struct Scan {
    rows: Vec<MatchedRow>,
    diagnostics: Vec<crate::tools::diagnostics::StructuredDiagnosticToolResult>,
    truncated: bool,
    /// As [`QueryOutcome::left_out`]; each such base also has its diagnostic.
    left_out: Option<RecordStoreError>,
}

/// Where the filters show every match to lie.
struct Hinted<'a> {
    folder: &'a str,
    includes_subfolders: bool,
}

/// A file named with no folder shows no folder to look in.
struct NoFolderHinted;

impl<'a> TryFrom<ScanRootHint<'a>> for Hinted<'a> {
    type Error = NoFolderHinted;

    fn try_from(hint: ScanRootHint<'a>) -> Result<Self, Self::Error> {
        let (folder, includes_subfolders) = match hint {
            ScanRootHint::Path(value) => (candidate_directory(value).ok_or(NoFolderHinted)?, false),
            ScanRootHint::Folder(value) => (value, false),
            ScanRootHint::InFolder(value) => (value, true),
        };
        Ok(Self {
            folder,
            includes_subfolders,
        })
    }
}

/// Enumerates markdown notes under the vault root, narrowed to a directory when [`scan_root_hint`] finds a safe one
/// in `filters`, and keeps those `filters` matches. `keep_body` retains each matched note's body for a caller that
/// returns it.
fn scan(
    filesystem: &Filesystem,
    roots: &VaultSet,
    root_id: VaultRootId,
    filters: Option<&Value>,
    graph: Option<&VaultSearchService>,
    keep_body: bool,
    uses: BodyUses,
) -> Result<Scan, ToolError> {
    let vault_root = join_relative(roots, root_id, "")?;
    let hinted = scan_root_hint(filters).and_then(|hint| Hinted::try_from(hint).ok());
    let narrowing = hinted.as_ref().and_then(|hinted| {
        let directory = (!hinted.folder.is_empty()).then_some(hinted.folder)?;
        let narrowed_root = join_relative(roots, root_id, directory).ok()?;
        Some((directory.to_owned(), narrowed_root))
    });

    // A hinted directory that does not exist, is not a directory, or is otherwise unusable falls back to the
    // unnarrowed vault root: `scan_root_hint` is documented as optimisation-only, so a failed narrowing attempt must
    // never surface as a `base_query` error, only as a slower scan.
    let narrowed = match narrowing {
        Some((directory, narrowed_root)) => match search_candidates(filesystem, &narrowed_root) {
            Ok(found) => Some((format!("{directory}/"), narrowed_root, found)),
            // A folder whose records cannot be served is never answered as though it held none.
            Err(error @ ToolError::Filesystem(FsError::Record { .. })) => return Err(error),
            Err(_) => None,
        },
        None => None,
    };
    let (prefix, scan_root, found) = if let Some(narrowed) = narrowed {
        narrowed
    } else {
        let found = search_candidates(filesystem, &vault_root)?;
        (String::new(), vault_root, found)
    };
    let FolderSearch {
        paths: candidates,
        mut notes,
        left_out,
    } = found;
    let mut paths = ScanPaths {
        roots,
        scan_root,
        directories: HashMap::new(),
    };
    // Each folder is asked about once, at its first candidate, and the answer is dropped with the scan.
    let mut walks: HashMap<PathBuf, FolderWalk> = HashMap::new();

    // `candidates` is bounded only by `MAX_SCANNED_FILES` (search_candidates'
    // own `max_results`), a DoS/memory safety valve far above any realistic
    // vault, never by `MAX_CANDIDATE_FILES`: every candidate the scan itself
    // found is filtered and sorted before any correctness-relevant cap
    // applies, so `sort`/`limit` are always evaluated against the complete
    // match set (see `MAX_CANDIDATE_FILES`'s own doc comment for why this
    // ordering matters).
    let truncated = candidates.len() > MAX_SCANNED_FILES;
    let candidates = &candidates[..candidates.len().min(MAX_SCANNED_FILES)];

    let mut rows = Vec::new();
    // A base that no match could lie in has no bearing on the answer, even when the whole vault was read to find it.
    let missed: Vec<&LeftOut> = left_out
        .iter()
        .filter(|base| {
            hinted
                .as_ref()
                .is_none_or(|hinted| base.area.overlaps(hinted.folder, hinted.includes_subfolders))
        })
        .collect();
    let mut diagnostics: Vec<_> = missed
        .iter()
        .map(|base| crate::tools::diagnostics::StructuredDiagnosticToolResult {
            code: base.error.code().to_owned(),
            path: base.base.clone(),
            message: format!("the records of this base are not among these results: {}", base.error),
        })
        .collect();
    for candidate in candidates {
        let relative = format!("{prefix}{candidate}");
        // A record already read with its folder is taken as it is: nothing on disk is asked about.
        let note = if let Some(record) = notes.take(&relative) {
            Some(Note::from(record))
        } else {
            let ScanEntry { path, folder } = paths.entry(candidate)?;
            let walk = walks
                .entry(folder.relative().to_path_buf())
                .or_insert_with(|| filesystem.walk_folder(&folder));
            let source = CandidateSource {
                filesystem,
                walk,
                path: &path,
            };
            match Note::read(&source) {
                // A file among the records of a base already named as left out is left out with them.
                Err(ToolError::Filesystem(FsError::Record { .. }))
                    if left_out.iter().any(|base| base.area.may_hold(&relative)) =>
                {
                    None
                }
                read => read?,
            }
        };
        let Some(note) = note else {
            continue;
        };
        let row = load_row(note, &relative, graph, keep_body, uses, &mut diagnostics)?;
        if evaluate_filters(filters, &row.row_context())? {
            rows.push(row);
        }
    }
    Ok(Scan {
        rows,
        diagnostics,
        truncated,
        left_out: missed.first().map(|base| base.error.clone()),
    })
}

/// The notes among which a base's record ids must be unique, as a filter: the folder its top-level filters name
/// (`file.inFolder("...")`, or `file.folder == "..."` for the notes directly in it), leaving out each folder's managed
/// `index` note, whatever else the filters say. A condition such as `status != "closed"` hides a record from the
/// base's views but never frees its id. Filters that name no folder define the base by its notes' properties, so the
/// notes they select are its records; filters that need the link graph (`file.backlinks`) to say which, and name no
/// folder, leave the whole vault (`None`), the one scope that cannot miss a record.
pub(crate) fn identity_scope(filters: Option<&Value>) -> Option<Value> {
    if let Some(folder) = records_folder(filters) {
        let quote = if folder.path.contains('"') { '\'' } else { '"' };
        let clause = if folder.includes_subfolders {
            format!("file.inFolder({quote}{}{quote})", folder.path)
        } else {
            format!("file.folder == {quote}{}{quote}", folder.path)
        };
        return Some(Value::String(format!("{clause} && file.basename != \"index\"")));
    }
    if filters.is_some_and(|filters| filters.to_string().contains(FILE_BACKLINKS_PROPERTY)) {
        return None;
    }
    filters.cloned()
}

/// One note a base's own top-level filters select: its vault-relative path and frontmatter.
pub(crate) struct ScopeRecord {
    pub(crate) path: String,
    pub(crate) frontmatter: Map<String, Value>,
}

/// The notes a base's filters select, as far as they can be told.
pub(crate) struct ScopeRecords {
    pub(crate) records: Vec<ScopeRecord>,
    /// Why a base whose records could be among them was left out, when one was.
    pub(crate) left_out: Option<RecordStoreError>,
}

/// Every note `scope` (a base's own top-level filters) selects, evaluated by the same scan and filter engine as a
/// view query and the id lookup, so "the records of a base" means one thing wherever it is asked: in a query, in a
/// write-time uniqueness check, and in the doctor.
///
/// # Errors
///
/// Returns [`ToolError::SearchDisabled`] when `scope` names `file.backlinks`, which no graph-free scan can evaluate
/// truthfully, [`ToolError::Invalid`] when the vault holds more notes than one scan reads (the records could then be
/// incomplete), or any filesystem or [`contextos_obsidian::BaseQueryError`] raised by the scan, with `scope` checked
/// against the filter grammar before any note is read.
pub(crate) fn scope_records(
    filesystem: &Filesystem,
    roots: &VaultSet,
    root_id: VaultRootId,
    scope: Option<&Value>,
) -> Result<ScopeRecords, ToolError> {
    if scope.is_some_and(|filters| filters.to_string().contains(FILE_BACKLINKS_PROPERTY)) {
        return Err(ToolError::SearchDisabled);
    }
    validate_filters(scope)?;
    let Scan {
        rows,
        truncated,
        left_out,
        ..
    } = scan(filesystem, roots, root_id, scope, None, false, BodyUses::from(scope))?;
    if truncated {
        return Err(ToolError::Invalid(
            "the vault holds more notes than one base scan reads, so the base's records cannot be listed in full",
        ));
    }
    let records = rows
        .into_iter()
        .map(|row| ScopeRecord {
            path: row.path,
            frontmatter: row.frontmatter,
        })
        .collect();
    Ok(ScopeRecords { records, left_out })
}

/// The most ids one lookup accepts.
const MAX_LOOKUP_IDS: usize = 100;

/// The ids one `base_query` lookup asks for: between one and [`MAX_LOOKUP_IDS`], each non-empty, none repeated, in
/// the order the caller gave them.
pub(crate) struct RecordIds(Vec<String>);

impl TryFrom<Vec<String>> for RecordIds {
    type Error = ToolError;

    fn try_from(ids: Vec<String>) -> Result<Self, Self::Error> {
        if ids.is_empty() {
            return Err(ToolError::Invalid("base_query ids must name at least one id"));
        }
        if ids.len() > MAX_LOOKUP_IDS {
            return Err(ToolError::Invalid("base_query ids accepts at most 100 ids in one call"));
        }
        if ids.iter().any(|id| id.trim().is_empty()) {
            return Err(ToolError::Invalid("base_query ids must not contain an empty id"));
        }
        let mut seen = std::collections::HashSet::new();
        if !ids.iter().all(|id| seen.insert(id.as_str())) {
            return Err(ToolError::Invalid("base_query ids must not repeat an id"));
        }
        Ok(Self(ids))
    }
}

/// One record a lookup found.
pub(crate) struct FoundRecord {
    pub(crate) id: String,
    pub(crate) path: String,
    pub(crate) content_hash: String,
    pub(crate) frontmatter: Map<String, Value>,
    pub(crate) content: Option<String>,
}

/// The outcome of one lookup: the records found in the order their ids were asked for, the ids no record holds, the
/// diagnostics gathered (unparseable notes and ids held by more than one record), and whether the scan stopped short.
pub(crate) struct LookupOutcome {
    pub(crate) records: Vec<FoundRecord>,
    pub(crate) not_found: Vec<String>,
    pub(crate) diagnostics: Vec<crate::tools::diagnostics::StructuredDiagnosticToolResult>,
    pub(crate) truncated: bool,
}

/// Looks up records by their frontmatter `id` among the notes `scope` (a base's top-level filters) selects, so one
/// call replaces a query and a read per record.
///
/// # Errors
///
/// Returns a [`ToolError`] for a filesystem failure reading the vault root, or any
/// [`contextos_obsidian::BaseQueryError`] raised by `scope`, which is checked against the filter grammar before any
/// note is read.
pub(crate) fn lookup(
    filesystem: &Filesystem,
    roots: &VaultSet,
    root_id: VaultRootId,
    scope: Option<&Value>,
    ids: &RecordIds,
    include_content: bool,
) -> Result<LookupOutcome, ToolError> {
    validate_filters(scope)?;
    let Scan {
        rows,
        mut diagnostics,
        truncated,
        ..
    } = scan(
        filesystem,
        roots,
        root_id,
        scope,
        None,
        include_content,
        BodyUses::from(scope),
    )?;
    let mut by_id: std::collections::HashMap<&str, Vec<MatchedRow>> =
        ids.0.iter().map(|id| (id.as_str(), Vec::new())).collect();
    for row in rows {
        let id = row.frontmatter.get("id").and_then(Value::as_str).map(str::to_owned);
        if let Some(matches) = id.as_deref().and_then(|id| by_id.get_mut(id)) {
            matches.push(row);
        }
    }
    let mut records = Vec::new();
    let mut not_found = Vec::new();
    for id in &ids.0 {
        let matches = by_id.remove(id.as_str()).unwrap_or_default();
        if matches.is_empty() {
            not_found.push(id.clone());
            continue;
        }
        if matches.len() > 1 {
            let paths: Vec<&str> = matches.iter().map(|row| row.path.as_str()).collect();
            diagnostics.push(crate::tools::diagnostics::StructuredDiagnosticToolResult {
                code: "query/base-query-duplicate-id".to_owned(),
                path: paths.join(", "),
                message: format!(
                    "{id} is held by {} records in this base's scope: {}",
                    matches.len(),
                    paths.join(", ")
                ),
            });
        }
        records.extend(matches.into_iter().map(|row| FoundRecord {
            id: id.clone(),
            path: row.path,
            content_hash: row.content_hash,
            frontmatter: row.frontmatter,
            content: row.body,
        }));
    }
    Ok(LookupOutcome {
        records,
        not_found,
        diagnostics,
        truncated,
    })
}

/// Answers a `base_query` call that asked for `ids`: checks the request carries `path` and nothing that only applies
/// to a view, reads the base's top-level filters as the lookup's scope, and looks the records up.
///
/// # Errors
///
/// Returns [`ToolError::Invalid`] for a request combining `ids` with `definition`, `view`, `limit`, or `format`, for
/// `include_content` without `ids`, or for ids [`RecordIds`] refuses; otherwise any error reading or parsing the base,
/// or from [`lookup`].
pub(crate) fn look_up_records(
    filesystem: &Filesystem,
    roots: &VaultSet,
    input: crate::tools::obsidian_types::BaseQueryToolInput,
) -> Result<crate::tools::obsidian_types::BaseQueryToolResult, ToolError> {
    let Some(ids) = input.ids else {
        return Err(ToolError::Invalid(
            "base_query include_content applies only to an ids lookup",
        ));
    };
    if input.definition.is_some() {
        return Err(ToolError::Invalid(
            "base_query ids look records up within an existing base, so they require path, not definition",
        ));
    }
    if input.view.is_some() || input.limit.is_some() || input.format.is_some() {
        return Err(ToolError::Invalid(
            "base_query ids are not accepted with view, limit, or format, which apply only to a view query",
        ));
    }
    let Some(raw) = input.path.as_deref() else {
        return Err(ToolError::Invalid(
            "base_query ids require path, the base to look records up in",
        ));
    };
    let ids = RecordIds::try_from(ids)?;
    let crate::tools::obsidian_types::BaseVaultPath(path) =
        crate::tools::obsidian_types::BaseVaultPath::try_from(crate::tools::obsidian_types::StructuredPathInput {
            roots,
            raw,
        })?;
    let source = filesystem.read_text(&ReadTextRequest {
        path: path.clone(),
        limit: None,
    })?;
    let document = contextos_obsidian::BaseDocument::try_from(source.content.as_str())?;
    let outcome = lookup(
        filesystem,
        roots,
        path.root_id(),
        document.definition().get("filters"),
        &ids,
        input.include_content.unwrap_or(false),
    )?;
    let content = std::iter::once("| id | path |\n| --- | --- |\n".to_owned())
        .chain(outcome.records.iter().map(|record| {
            format!(
                "| {} | {} |\n",
                record.id.replace('|', "\\|"),
                record.path.replace('|', "\\|")
            )
        }))
        .collect::<String>();
    let diagnostics = document
        .diagnostics()
        .into_iter()
        .map(crate::tools::diagnostics::StructuredDiagnosticToolResult::from)
        .chain(outcome.diagnostics)
        .collect();
    Ok(crate::tools::obsidian_types::BaseQueryToolResult {
        content,
        columns: Vec::new(),
        matched: outcome.records.len(),
        truncated: outcome.truncated,
        diagnostics,
        records: Some(outcome.records.into_iter().map(Into::into).collect()),
        not_found: Some(outcome.not_found),
    })
}

/// Resolves `suffix` (vault-root-relative, forward-slash separated; empty
/// for the vault root itself) as a [`VaultPath`], via the same "absolute
/// root path, then re-resolve" approach `links_read` already uses
/// (`tools/obsidian.rs::read_links`) to obtain an unambiguous whole-vault
/// `VaultPath` from a root id alone.
fn join_relative(roots: &VaultSet, root_id: VaultRootId, suffix: &str) -> Result<VaultPath, ToolError> {
    let root = roots
        .iter()
        .nth(usize::try_from(root_id)?)
        .ok_or(ToolError::Invalid("configured root not found"))?;
    let absolute = if suffix.is_empty() {
        root.path().to_path_buf()
    } else {
        root.path().join(suffix)
    };
    let raw = absolute
        .to_str()
        .ok_or(ToolError::Invalid("vault path must be valid UTF-8"))?;
    Ok(VaultPath::try_from(VaultPathInput { roots, raw })?)
}

/// One candidate's validated path and that of the folder it is directly in.
struct ScanEntry {
    path: VaultPath,
    folder: VaultPath,
}

/// The paths of one scan's candidates, built from the directory the scan walked: each directory on the way to a
/// candidate is validated once, and each candidate then costs one inspection of its own entry, rather than every
/// candidate resolving its whole ancestry from the vault root again.
struct ScanPaths<'a> {
    roots: &'a VaultSet,
    scan_root: VaultPath,
    /// Directories already validated, by their path relative to `scan_root`.
    directories: HashMap<PathBuf, VaultPath>,
}

impl ScanPaths<'_> {
    /// The validated path of `candidate`, a path relative to the scan root as the walk reported it.
    fn entry(&mut self, candidate: &str) -> Result<ScanEntry, ToolError> {
        let candidate = Path::new(candidate);
        let mut directory = self.scan_root.clone();
        let mut walked = PathBuf::new();
        let mut names = candidate.components().peekable();
        while let Some(component) = names.next() {
            let Component::Normal(name) = component else {
                return Err(ToolError::Invalid("a scanned path is not a plain relative path"));
            };
            let name = name
                .to_str()
                .ok_or(ToolError::Invalid("vault path must be valid UTF-8"))?;
            if names.peek().is_none() {
                let path = VaultPath::try_from(VaultChildInput {
                    roots: self.roots,
                    parent: &directory,
                    name,
                })?;
                return Ok(ScanEntry {
                    path,
                    folder: directory,
                });
            }
            walked.push(name);
            directory = if let Some(known) = self.directories.get(&walked) {
                known.clone()
            } else {
                let resolved = VaultPath::try_from(VaultChildInput {
                    roots: self.roots,
                    parent: &directory,
                    name,
                })?;
                self.directories.insert(walked.clone(), resolved.clone());
                resolved
            };
        }
        Err(ToolError::Invalid("a scanned path is empty"))
    }
}

fn search_candidates(filesystem: &Filesystem, root: &VaultPath) -> Result<FolderSearch, ToolError> {
    Ok(filesystem.search_folder(&SearchFilesRequest {
        path: root.clone(),
        pattern: CANDIDATE_PATTERN.to_owned(),
        exclude_patterns: vec![".git/**".to_owned(), ".contextos/**".to_owned()],
        max_results: MAX_SCANNED_FILES.saturating_add(1),
    })?)
}

/// Returns the parent directory of a [`ScanRootHint::Path`] value, or
/// `None` when the hint has no `/` to derive a safe subdirectory from (a
/// bare filename hint is left unnarrowed rather than guessed at).
/// [`ScanRootHint::Folder`] values are already a directory and are used
/// directly by the caller instead.
fn candidate_directory(hint: &str) -> Option<&str> {
    if let Some(stripped) = hint.strip_suffix('/') {
        return (!stripped.is_empty()).then_some(stripped);
    }
    hint.rsplit_once('/')
        .map(|(directory, _)| directory)
        .filter(|directory| !directory.is_empty())
}

/// Stable multi-key sort applying each [`SortKey`] in reverse, the
/// standard technique for building a multi-key ordering from repeated
/// single-key stable sorts.
fn sort_rows(sort: &[SortKey], rows: &mut [MatchedRow]) -> Result<(), ToolError> {
    for key in sort.iter().rev() {
        let mut failure = None;
        rows.sort_by(|a, b| {
            if failure.is_some() {
                return Ordering::Equal;
            }
            let value_a = resolve_property(&key.property, &a.row_context(), "sort");
            let value_b = resolve_property(&key.property, &b.row_context(), "sort");
            match (value_a, value_b) {
                (Ok(value_a), Ok(value_b)) => {
                    let ordering = compare_values(value_a.as_ref(), value_b.as_ref());
                    if key.descending { ordering.reverse() } else { ordering }
                }
                (Err(error), _) | (_, Err(error)) => {
                    failure = Some(error);
                    Ordering::Equal
                }
            }
        });
        if let Some(error) = failure {
            return Err(ToolError::from(error));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "base_query_test.rs"]
mod tests;
