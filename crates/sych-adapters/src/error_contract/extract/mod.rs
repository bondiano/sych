//! In-process AST extraction of enclosing functions, attached docs and error-propagation cues
//! for Rust (`syn`), TypeScript/JavaScript (`oxc`) and Python (`tree-sitter-python`).
//! Works identically when no LSP server is available and executes zero repository code.

mod python;
mod rust;
mod typescript;

use sych_core::Language;

/// Extracted function metadata on one revision of a file.
#[derive(Debug, Clone)]
pub(super) struct FunctionInfo {
    pub symbol: String,
    pub leaf: String,
    pub fn_start: u32,
    pub fn_end: u32,
    pub doc_span: Option<(u32, u32)>,
    pub doc_mentions_errors: bool,
    pub is_test_or_drop: bool,
    pub returns_result: bool,
    pub try_ops: u32,
    pub err_exprs: u32,
    pub raises_or_throws: u32,
    /// `(start_line, end_line, snippet)` of fallback combinators inside the function body.
    pub fallback_combinators: Vec<(u32, u32, String)>,
}

/// Extracts enclosing functions/methods and their doc spans for supported languages.
pub(super) fn functions(
    language: Language,
    path: &str,
    source: &str,
) -> Result<Vec<FunctionInfo>, String> {
    match language {
        Language::Rust => rust::functions(source),
        Language::Typescript => typescript::functions(path, source),
        Language::Python => python::functions(source),
        Language::Go => Ok(Vec::new()),
    }
}
