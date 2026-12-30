//! One candidate of a `base_query` scan: the note as it was read, from a file or with its folder's records, and the
//! row built from it.

use contextos_core::{ContentHash, FolderWalk, HeldRecord, RecordContent, VaultPath};
use contextos_fs::{Filesystem, FsError, ReadTextRequest};
use contextos_obsidian::{FileMetadata, FrontmatterDocument, LinkCollection, QueryDefinition, RowContext};
use contextos_search::{SearchError, VaultSearchService};
use serde_json::{Map, Value};
use time::{OffsetDateTime, UtcOffset};

use crate::tool_error::ToolError;
use crate::tools::diagnostics::StructuredDiagnosticToolResult;

/// One matched row's owned data, kept alive across the scan so it can be
/// sorted and rendered once every candidate file has been evaluated.
pub(super) struct MatchedRow {
    pub(super) frontmatter: Map<String, Value>,
    pub(super) content_hash: String,
    /// The body below the frontmatter, kept only when the scan was asked to keep it.
    pub(super) body: Option<String>,
    pub(super) name: String,
    pub(super) basename: String,
    pub(super) path: String,
    pub(super) ext: String,
    pub(super) folder: String,
    pub(super) size: u64,
    pub(super) ctime: Option<String>,
    pub(super) mtime: Option<String>,
    pub(super) tags: Vec<String>,
    pub(super) links: Vec<String>,
    pub(super) embeds: Vec<String>,
    pub(super) backlinks: Vec<String>,
}

impl MatchedRow {
    pub(super) fn row_context(&self) -> RowContext<'_> {
        RowContext {
            frontmatter: &self.frontmatter,
            file: FileMetadata {
                name: &self.name,
                basename: &self.basename,
                path: &self.path,
                ext: &self.ext,
                folder: &self.folder,
                size: self.size,
                ctime: self.ctime.as_deref(),
                mtime: self.mtime.as_deref(),
            },
            tags: &self.tags,
            links: &self.links,
            embeds: &self.embeds,
            backlinks: &self.backlinks,
        }
    }
}

/// What one candidate is read through: its folder's walk, and its own path.
pub(super) struct CandidateSource<'a> {
    pub(super) filesystem: &'a Filesystem,
    pub(super) walk: &'a FolderWalk,
    pub(super) path: &'a VaultPath,
}

/// Which of the things that take reading a note's body through a query refers to. What it never refers to is not
/// worked out, since no result can then differ.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct BodyUses {
    pub(super) tags: bool,
    pub(super) links: bool,
    pub(super) embeds: bool,
}

impl From<&QueryDefinition> for BodyUses {
    fn from(value: &QueryDefinition) -> Self {
        let written = [
            value.filters.as_ref().map(Value::to_string).unwrap_or_default(),
            value.columns.join(" "),
            value
                .sort
                .iter()
                .map(|key| key.property.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            Value::Object(value.formulas.clone()).to_string(),
        ];
        Self::from(&written[..])
    }
}

/// A scan that returns rows' frontmatter refers to no more than its filters do.
impl From<Option<&Value>> for BodyUses {
    fn from(filters: Option<&Value>) -> Self {
        Self::from(&[filters.map(Value::to_string).unwrap_or_default()][..])
    }
}

/// Found by name anywhere in what was written, which can only ever work out more than is needed.
impl From<&[String]> for BodyUses {
    fn from(written: &[String]) -> Self {
        let names = |name: &str| written.iter().any(|text| text.contains(name));
        Self {
            tags: names("file.tags") || names("file.hasTag"),
            links: names("file.links"),
            embeds: names("file.embeds"),
        }
    }
}

/// What a row is built from, the same whether it came from a file or with its folder's records.
pub(super) struct Note {
    content: RecordContent,
    content_hash: ContentHash,
    size: u64,
    created: Option<OffsetDateTime>,
    modified: Option<OffsetDateTime>,
}

impl From<HeldRecord> for Note {
    fn from(value: HeldRecord) -> Self {
        Self {
            content: value.content,
            content_hash: value.entry.content_hash,
            size: value.entry.size,
            created: Some(value.entry.created),
            modified: Some(value.entry.modified),
        }
    }
}

impl Note {
    /// Reads one candidate file, or `None` when it cannot be read (permissions, size limits, or a concurrent deletion
    /// mid-scan): a single unreadable candidate is skipped rather than failing the whole query, the same
    /// graceful-degradation discipline `contextos_search::IndexedDocument` already applies to indexing.
    pub(super) fn read(candidate: &CandidateSource<'_>) -> Result<Option<Self>, ToolError> {
        let request = ReadTextRequest {
            path: candidate.path.clone(),
            limit: None,
        };
        match candidate.filesystem.read_text_in(candidate.walk, &request) {
            Ok(source) => Ok(Some(Self {
                content: RecordContent::Text(source.content),
                content_hash: source.content_hash,
                size: source.size,
                created: source.created,
                modified: source.modified,
            })),
            Err(error @ FsError::Record { .. }) => Err(error.into()),
            Err(_) => Ok(None),
        }
    }
}

/// Builds the [`MatchedRow`] of one candidate from its [`Note`].
/// Frontmatter that fails to parse degrades to an empty frontmatter map
/// with the whole file treated as body, appending a `format/frontmatter`
/// entry to `diagnostics` naming the candidate: every frontmatter-backed
/// column resolves to `null` for this row, and any filter referencing a
/// frontmatter property silently cannot match it, so the caller needs to
/// know why rather than read an empty result as "genuinely no matches".
/// Malformed wikilink syntax degrades `links`/`embeds` to empty lists
/// rather than failing the row (no diagnostic: less consequential, and
/// `links_read` already reports malformed-link errors directly for a
/// caller who cares); a candidate not yet present in the link graph
/// degrades `backlinks` to an empty list for the same reason, since
/// `base_query` runs a fresh filesystem scan independent of the graph's
/// own index state. Any other graph failure (the graph specifically
/// disabled for this vault, distinct from the whole-vault
/// [`ToolError::SearchDisabled`] gate `run` already applies before
/// scanning) fails the whole query rather than silently reporting empty
/// backlinks as a real answer.
pub(super) fn load_row(
    note: Note,
    relative: &str,
    graph: Option<&VaultSearchService>,
    keep_body: bool,
    uses: BodyUses,
    diagnostics: &mut Vec<StructuredDiagnosticToolResult>,
) -> Result<MatchedRow, ToolError> {
    let (frontmatter, body) = match note.content {
        RecordContent::Fields { fields, body } => (fields, body),
        RecordContent::Text(text) => match FrontmatterDocument::try_from(text.as_str()) {
            Ok(parsed) => (parsed.frontmatter().clone(), parsed.body().to_owned()),
            Err(error) => {
                diagnostics.push(StructuredDiagnosticToolResult {
                    code: error.code().to_owned(),
                    path: relative.to_owned(),
                    message: error.to_string(),
                });
                (Map::new(), text)
            }
        },
    };
    let tags = if uses.tags {
        contextos_core::extract_tags(&frontmatter, &body)
    } else {
        Vec::new()
    };
    let file_path = std::path::Path::new(relative);
    let name = file_path
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or_default()
        .to_owned();
    let basename = file_path
        .file_stem()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or_default()
        .to_owned();
    let ext = file_path
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or_default()
        .to_owned();
    let folder = file_path
        .parent()
        .and_then(std::path::Path::to_str)
        .unwrap_or_default()
        .to_owned();
    let (mut links, mut embeds) = (Vec::new(), Vec::new());
    if (uses.links || uses.embeds)
        && let Ok(collection) = LinkCollection::try_from(body.as_str())
    {
        for link in collection.outgoing() {
            if link.embed() {
                embeds.push(link.target.clone());
            } else {
                links.push(link.target.clone());
            }
        }
    }
    let backlinks = match graph {
        Some(service) => match service.graph_backlinks(relative) {
            Ok(view) => {
                let mut paths: Vec<String> = view.edges.into_iter().map(|edge| edge.from).collect();
                paths.sort();
                paths.dedup();
                paths
            }
            // A candidate the fresh filesystem scan just found but the
            // graph's own index has not yet caught up to degrades to an
            // empty backlink list, the same tolerance this function already
            // gives frontmatter-parse and wikilink-parse failures. Any
            // other failure (graph disabled for this vault specifically,
            // even though some other search feature is on) is a whole-vault
            // capability gap, not a per-candidate one: propagate it rather
            // than silently reporting "no backlinks" as if it were a real
            // answer.
            Err(SearchError::UnknownNote { .. }) => Vec::new(),
            Err(error) => return Err(ToolError::from(error)),
        },
        None => Vec::new(),
    };
    let content_hash: &str = (&note.content_hash).into();
    Ok(MatchedRow {
        frontmatter,
        content_hash: content_hash.to_owned(),
        body: keep_body.then_some(body),
        name,
        basename,
        path: relative.to_owned(),
        ext,
        folder,
        size: note.size,
        // In one offset wherever they were kept, since they are compared and sorted as text.
        ctime: note.created.map(|value| value.to_offset(UtcOffset::UTC).to_string()),
        mtime: note.modified.map(|value| value.to_offset(UtcOffset::UTC).to_string()),
        tags,
        links,
        embeds,
        backlinks,
    })
}
