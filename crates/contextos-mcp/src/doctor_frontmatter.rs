//! The `Frontmatter validity` doctor check: every note's YAML frontmatter reads as the frontmatter tools read it.

use contextos_core::{VaultPath, VaultPathInput, VaultSet};
use contextos_fs::{Filesystem, ReadTextRequest, SearchFilesRequest};
use contextos_obsidian::FrontmatterDocument;

use super::{DoctorCheck, DoctorError, root_path};
use crate::doctor_kind::DoctorKind;

/// Vault-wide YAML frontmatter validity scan. Reuses the same
/// strict parser `frontmatter_read`/`frontmatter_update`
/// (`contextos_obsidian::FrontmatterDocument`) already enforce, so a file
/// this check passes is guaranteed parseable by those tools too. Always
/// `auto_fixable: false`: reformatting or repairing a caller's YAML is out
/// of scope, per the reject-never-repair non-negotiable.
///
/// Reuses `Filesystem::search_files` (the same traversal `fs_search_files`
/// uses, already honouring the vault's `hidden` configuration) rather than
/// a bespoke walk, for consistent behaviour across every enumeration
/// surface. A file that cannot be read as UTF-8 text
/// at all (binary, oversized, or a genuine I/O race) is skipped rather
/// than reported: that is a different problem outside this check's scope,
/// and every other doctor check already leaves file-level read failures to
/// the purpose-built reading tools.
pub(super) fn frontmatter_check(
    root: &contextos_core::VaultRoot,
    roots: &VaultSet,
    filesystem: &Filesystem,
) -> Result<DoctorCheck, DoctorError> {
    const MAX_REPORTED: usize = 10;

    let matches = filesystem.search_files(&SearchFilesRequest {
        path: root_path(root, roots)?,
        pattern: "**/*.md".to_owned(),
        exclude_patterns: Vec::new(),
        max_results: usize::MAX,
    })?;

    let mut invalid = Vec::new();
    for relative in &matches {
        let absolute = root.path().join(relative);
        let Some(raw) = absolute.to_str() else {
            continue;
        };
        let Ok(file_path) = VaultPath::try_from(VaultPathInput { roots, raw }) else {
            continue;
        };
        let Ok(read) = filesystem.read_text(&ReadTextRequest {
            path: file_path,
            limit: None,
        }) else {
            continue;
        };
        if let Err(error) = FrontmatterDocument::try_from(read.content.as_str())
            && !is_valid_once_placeholders_are_substituted(&read.content)
        {
            invalid.push(format!("{relative}: {error}"));
        }
    }

    if invalid.is_empty() {
        return Ok(DoctorCheck::pass(
            DoctorKind::Frontmatter,
            format!("{} markdown files scanned", matches.len()),
        ));
    }
    let mut listed = invalid
        .iter()
        .take(MAX_REPORTED)
        .cloned()
        .collect::<Vec<_>>()
        .join("; ");
    if invalid.len() > MAX_REPORTED {
        use std::fmt::Write as _;
        let _ = write!(listed, ", and {} more", invalid.len() - MAX_REPORTED);
    }
    Ok(DoctorCheck::fail(
        DoctorKind::Frontmatter,
        format!(
            "{} of {} markdown files have invalid YAML frontmatter: {listed}",
            invalid.len(),
            matches.len()
        ),
        "Correct the YAML frontmatter in the listed file(s) without changing the note body, \
         then rerun the doctor.",
    ))
}

/// True when `content`'s frontmatter parses once every `{{...}}` token is
/// replaced by a YAML-safe placeholder scalar. `{{...}}` is the vault's
/// operator-facing "unresolved placeholder" convention (the same one
/// the plugin's `vault_lint.py` `UNRESOLVED_PLACEHOLDER_RE`
/// recognises), used generally, not only under a `templates/` directory.
/// An unquoted `{` opens a YAML flow mapping, so a plain scalar value
/// containing this convention fails strict parsing on syntax alone. This
/// re-check exists to tell that apart from a genuine structural error: the
/// substitution only ever changes placeholder spans, so an unrelated
/// mistake elsewhere in the same frontmatter block still fails both
/// attempts and is still reported.
fn is_valid_once_placeholders_are_substituted(content: &str) -> bool {
    if !content.contains("{{") {
        return false;
    }
    FrontmatterDocument::try_from(substitute_placeholders(content).as_str()).is_ok()
}

/// Replaces every `{{...}}` span with a fixed, unquoted placeholder word.
/// Non-nesting: the first `}}` after a `{{` closes it. A `{{` with no
/// closing `}}` is left untouched (not a well-formed placeholder).
///
/// Deliberately unquoted rather than a quoted scalar (`"placeholder"`):
/// real placeholders are not always the entire value. A quoted
/// replacement breaks in two cases found live against an operator vault:
/// trailing literal text after the placeholder on the same line (`{{Hat
/// Name}} Hat` becomes `"placeholder" Hat`, invalid: text after a closed
/// quoted scalar), and a placeholder already nested inside a quoted
/// string (`"[[{{slug}}]]"` becomes `"[["placeholder"]]"`, injecting `"`
/// characters mid-string). A single unquoted word is a valid YAML plain
/// scalar fragment in both positions.
fn substitute_placeholders(content: &str) -> String {
    let mut result = String::with_capacity(content.len());
    let mut rest = content;
    while let Some(start) = rest.find("{{") {
        result.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        if let Some(end) = after_open.find("}}") {
            result.push_str("PLACEHOLDER");
            rest = &after_open[end + 2..];
        } else {
            result.push_str(&rest[start..]);
            rest = "";
        }
    }
    result.push_str(rest);
    result
}
