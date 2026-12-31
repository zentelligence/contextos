//! Diagnostic/validation result shapes shared by the Obsidian structured
//! formats (`base_*`, `canvas_*`) and Mermaid (`mermaid_validate`,
//! `mermaid_render`): all three report the same
//! `{code, path, message}`-shaped diagnostic and the same
//! `{valid, diagnostics}`-shaped validation result. Each domain owns its
//! own `From<XDiagnostic>`/`From<XValidationSource>` conversion into these
//! shared types (in `tools::obsidian`/`tools::mermaid`), keeping the shape
//! centralised without coupling the domains to each other.

use contextos_core::LeftOut;
use rmcp::schemars;
use serde::Serialize;

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(crate) struct StructuredDiagnosticToolResult {
    pub(crate) code: String,
    pub(crate) path: String,
    pub(crate) message: String,
}

/// A base whose records are not among a result, because they cannot be read.
impl From<&LeftOut> for StructuredDiagnosticToolResult {
    fn from(value: &LeftOut) -> Self {
        Self {
            code: value.error.code().to_owned(),
            path: value.base.clone(),
            message: format!("the records of this base are not among these results: {}", value.error),
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(crate) struct StructuredValidationToolResult {
    pub(crate) valid: bool,
    pub(crate) diagnostics: Vec<StructuredDiagnosticToolResult>,
}
