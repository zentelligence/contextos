use contextos_obsidian::{FrontmatterDocument, FrontmatterError};
use serde_json::{Map, Value};

/// Filesystem kind represented by a managed index row.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum IndexEntryKind {
    Directory,
    File,
}

/// One currently discovered directory entry, its resolved display title, and
/// its derived summary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IndexEntry {
    pub name: String,
    pub kind: IndexEntryKind,
    pub title: String,
    pub suggested_summary: String,
}

/// Inputs used to derive one entry's display title, independent of its summary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IndexTitleInput<'a> {
    pub filename: &'a str,
    pub source: Option<&'a str>,
}

/// One entry's resolved display title, for the managed Item column's wikilink text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IndexTitle(String);

/// Inputs used to derive a new managed-row summary, sourced only from an
/// entry's own frontmatter `description`, `summary`, or `excerpt` property.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IndexSummaryInput<'a> {
    pub source: Option<&'a str>,
}

/// One single-line summary suitable for a managed index row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IndexSummary(String);

impl<'a> From<&'a IndexTitle> for &'a str {
    fn from(value: &'a IndexTitle) -> Self {
        &value.0
    }
}

impl TryFrom<IndexTitleInput<'_>> for IndexTitle {
    type Error = FrontmatterError;

    fn try_from(value: IndexTitleInput<'_>) -> Result<Self, Self::Error> {
        let document = value.source.map(FrontmatterDocument::try_from).transpose()?;
        Ok(Self::from(EntryFields {
            filename: value.filename,
            frontmatter: document.as_ref().map(FrontmatterDocument::frontmatter),
        }))
    }
}

/// An entry's name and the frontmatter it has, when it has any.
#[derive(Clone, Copy)]
pub(crate) struct EntryFields<'a> {
    pub(crate) filename: &'a str,
    pub(crate) frontmatter: Option<&'a Map<String, Value>>,
}

impl From<EntryFields<'_>> for IndexTitle {
    fn from(value: EntryFields<'_>) -> Self {
        let title = value
            .frontmatter
            .and_then(|frontmatter| frontmatter.get("title"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|title| !title.is_empty());
        match title {
            Some(title) => Self(title.to_owned()),
            None => Self(directory_title(
                value.filename.strip_suffix(".md").unwrap_or(value.filename),
            )),
        }
    }
}

impl<'a> From<&'a IndexSummary> for &'a str {
    fn from(value: &'a IndexSummary) -> Self {
        &value.0
    }
}

impl TryFrom<IndexSummaryInput<'_>> for IndexSummary {
    type Error = FrontmatterError;

    fn try_from(value: IndexSummaryInput<'_>) -> Result<Self, Self::Error> {
        let document = value.source.map(FrontmatterDocument::try_from).transpose()?;
        Ok(document.map_or_else(|| Self(String::new()), |document| Self::from(document.frontmatter())))
    }
}

impl From<&Map<String, Value>> for IndexSummary {
    fn from(frontmatter: &Map<String, Value>) -> Self {
        let summary = ["description", "summary", "excerpt"]
            .iter()
            .filter_map(|field| frontmatter.get(*field).and_then(Value::as_str))
            .map(str::trim)
            .find(|text| !text.is_empty());
        Self(summary.unwrap_or_default().to_owned())
    }
}

pub(crate) fn directory_title(value: &str) -> String {
    value
        .split(['-', '_', ' '])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut characters = word.chars();
            match characters.next() {
                Some(first) => first.to_uppercase().chain(characters).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
