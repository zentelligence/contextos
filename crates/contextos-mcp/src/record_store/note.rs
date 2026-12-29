//! A record and the note text it stands for. The text is what every reader of a record's path sees, so it is produced
//! one way only, and its hash and size are the record's.

use contextos_core::ContentHash;
use contextos_obsidian::{FrontmatterDocument, FrontmatterInput};
use contextos_records::{Record, RecordColumns, RecordColumnsError};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::error::RecordIssue;

/// A record's fields and body, with the columns that order them.
pub(super) struct RecordFields<'a> {
    pub(super) frontmatter: &'a Map<String, Value>,
    pub(super) body: &'a str,
    pub(super) columns: &'a RecordColumns,
}

/// A record's note text, with the hash and size a reader of it sees.
pub(super) struct RenderedNote {
    pub(super) text: String,
    pub(super) content_hash: ContentHash,
    pub(super) size: u64,
}

impl TryFrom<RecordFields<'_>> for RenderedNote {
    type Error = RecordIssue;

    fn try_from(value: RecordFields<'_>) -> Result<Self, Self::Error> {
        let document = FrontmatterDocument::from(FrontmatterInput {
            frontmatter: value.columns.arrange(value.frontmatter),
            body: value.body.to_owned(),
        });
        let text = String::try_from(&document)?;
        let content_hash = ContentHash::from(<[u8; 32]>::from(Sha256::digest(text.as_bytes())));
        let size = u64::try_from(text.len()).unwrap_or(u64::MAX);
        Ok(Self {
            text,
            content_hash,
            size,
        })
    }
}

/// Note text submitted for the record at `path`.
pub(super) struct SubmittedNote<'a> {
    pub(super) path: &'a str,
    pub(super) text: &'a str,
    pub(super) columns: &'a RecordColumns,
}

/// A record read from submitted text and checked against the columns, with the text it will read as.
pub(super) struct CheckedRecord {
    pub(super) record: Record,
    pub(super) note: RenderedNote,
}

impl TryFrom<SubmittedNote<'_>> for CheckedRecord {
    type Error = RecordIssue;

    fn try_from(value: SubmittedNote<'_>) -> Result<Self, Self::Error> {
        let document = FrontmatterDocument::try_from(value.text)?;
        value.columns.check(document.frontmatter())?;
        if document
            .frontmatter()
            .get("id")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            return Err(RecordColumnsError::RequiredField { name: "id".to_owned() }.into());
        }
        let frontmatter = value.columns.arrange(document.frontmatter());
        let note = RenderedNote::try_from(RecordFields {
            frontmatter: &frontmatter,
            body: document.body(),
            columns: value.columns,
        })?;
        // Text that would not read back as the same record is refused rather than altered.
        let reread = FrontmatterDocument::try_from(note.text.as_str())?;
        if reread.frontmatter() != &frontmatter || reread.body() != document.body() {
            return Err(RecordIssue::Unrepresentable {
                path: value.path.to_owned(),
            });
        }
        Ok(Self {
            record: Record {
                path: value.path.to_owned(),
                frontmatter,
                body: document.body().to_owned(),
                content_hash: note.content_hash.clone(),
                size: note.size,
            },
            note,
        })
    }
}
