//! Bounded caller and test resolution for error-contract review: uses LSP `SemanticFacts`
//! when ready, and falls back to bounded literal search over pinned Git blobs when LSP is
//! unavailable — always recording an explicit limitation on fallback.

use sych_core::error_contract::CallerSource;
use sych_core::{
    BackendStatus, CodeRef, PathClass, QueryStatus, ReadError, RepoPath, SemanticFacts,
    SnapshotReader, SourceSide, SymbolFacts, SyntaxFacts, SyntaxKind, classify, is_secret_path,
};

use crate::git::LocalSnapshot;

const WINDOW_RADIUS: u32 = 8;
const WINDOW_MAX_BYTES: usize = 4096;

pub(super) struct CallerQuery<'a> {
    pub path: &'a RepoPath,
    pub base_path: Option<&'a RepoPath>,
    pub leaf: &'a str,
    pub base_leaf: Option<&'a str>,
    pub head_fn: (u32, u32),
    pub max_callers: usize,
    pub max_function_lines: u32,
}

pub(super) struct ResolvedCallers {
    pub source: CallerSource,
    pub callers: Vec<CodeRef>,
    pub caller_tests: Vec<CodeRef>,
    pub limitations: Vec<String>,
}

/// Resolves callers via LSP when `SemanticFacts` are ready and answered, else falls back to
/// bounded fixed-string search over pinned Git objects.
pub(super) fn resolve(
    snapshot: &LocalSnapshot,
    query: &CallerQuery<'_>,
    semantic: &[SemanticFacts],
    syntax: &[SyntaxFacts],
) -> ResolvedCallers {
    let head_facts = semantic.iter().find(|f| {
        f.side == SourceSide::Head && f.query_scope.iter().any(|p| p == query.path.as_str())
    });
    if let Some(facts) = head_facts
        && facts.status == BackendStatus::Ready
        && let Some(sym) = matching_symbol(facts, query.path, query.leaf, query.head_fn)
        && sym.callers.status == QueryStatus::Answered
    {
        return from_lsp(sym, query, syntax);
    }

    let reason = match head_facts {
        None => "no semantic facts (LSP unavailable or --semantic off)".to_owned(),
        Some(f) if f.status != BackendStatus::Ready => format!(
            "semantic backend {:?}{}",
            f.status,
            f.limitations
                .last()
                .map(|l| format!(": {l}"))
                .unwrap_or_default()
        ),
        Some(_) => format!("symbol `{}` callers not answered by LSP", query.leaf),
    };
    from_text_search(snapshot, query, syntax, &reason)
}

fn matching_symbol<'a>(
    facts: &'a SemanticFacts,
    path: &RepoPath,
    leaf: &str,
    fn_lines: (u32, u32),
) -> Option<&'a SymbolFacts> {
    facts
        .symbols
        .iter()
        .filter(|s| &s.definition.path == path)
        .find(|s| {
            let name_match = s.name == leaf
                || s.name.ends_with(&format!(".{leaf}"))
                || s.name.ends_with(&format!("::{leaf}"));
            let overlaps =
                s.definition.start_line <= fn_lines.1 && fn_lines.0 <= s.definition.end_line;
            name_match && overlaps
        })
        .or_else(|| {
            facts.symbols.iter().find(|s| {
                &s.definition.path == path
                    && s.definition.start_line <= fn_lines.1
                    && fn_lines.0 <= s.definition.end_line
            })
        })
}

fn is_test_ref(r: &CodeRef, syntax: &[SyntaxFacts]) -> bool {
    if classify(r.path.as_str(), false) == PathClass::Test {
        return true;
    }

    syntax
        .iter()
        .filter(|d| d.side == r.side)
        .flat_map(|d| &d.facts)
        .any(|f| {
            f.kind == SyntaxKind::TestModule
                && f.code_ref.path == r.path
                && (f.code_ref.start_line..=f.code_ref.end_line).contains(&r.start_line)
        })
}

fn push_unique(target: &mut Vec<CodeRef>, r: CodeRef, max: usize) {
    if target.len() >= max {
        return;
    }

    let dup = target.iter().any(|existing| {
        existing.side == r.side
            && existing.path == r.path
            && existing.start_line <= r.end_line
            && r.start_line <= existing.end_line
    });
    if !dup {
        target.push(r);
    }
}

fn from_lsp(sym: &SymbolFacts, query: &CallerQuery<'_>, syntax: &[SyntaxFacts]) -> ResolvedCallers {
    let mut callers = Vec::new();
    let mut caller_tests = Vec::new();
    let mut limitations = Vec::new();

    // Prefer whole calling constructs within the span bound, then individual call sites.
    let constructs = sym
        .calling_constructs
        .iter()
        .filter(|r| r.end_line.saturating_sub(r.start_line) < query.max_function_lines);
    for r in constructs.chain(&sym.callers.refs) {
        if r == &sym.definition {
            continue;
        }

        if is_test_ref(r, syntax) {
            push_unique(&mut caller_tests, r.clone(), query.max_callers);
        } else {
            push_unique(&mut callers, r.clone(), query.max_callers);
        }
    }
    for r in &sym.references.refs {
        if r != &sym.definition && is_test_ref(r, syntax) {
            push_unique(&mut caller_tests, r.clone(), query.max_callers);
        }
    }
    if !sym.callers.unresolved.is_empty() {
        limitations.push(format!(
            "LSP callers of `{}` had {} unresolved location(s)",
            query.leaf,
            sym.callers.unresolved.len()
        ));
    }

    ResolvedCallers {
        source: CallerSource::Lsp,
        callers,
        caller_tests,
        limitations,
    }
}

fn expand_window(hit: &CodeRef, reader: &dyn SnapshotReader) -> CodeRef {
    let mut radius = WINDOW_RADIUS;
    while radius > 0 {
        let start = hit.start_line.saturating_sub(radius).max(1);
        let end = hit.end_line.saturating_add(radius);
        let reference = match reader.code_ref(hit.side, &hit.path, start, end) {
            Err(ReadError::LineRange { line_count, .. }) if line_count >= hit.end_line => {
                reader.code_ref(hit.side, &hit.path, start, end.min(line_count))
            }
            other => other,
        };
        let Ok(reference) = reference else {
            return hit.clone();
        };
        match reader.read_span(&reference) {
            Ok(span) if span.text.len() <= WINDOW_MAX_BYTES => return reference,
            Ok(_) => radius /= 2,
            Err(_) => return hit.clone(),
        }
    }
    hit.clone()
}

fn from_text_search(
    snapshot: &LocalSnapshot,
    query: &CallerQuery<'_>,
    syntax: &[SyntaxFacts],
    reason: &str,
) -> ResolvedCallers {
    let hidden = snapshot.manifest.hidden_paths();
    let needle = format!("{}(", query.leaf);
    let mut callers = Vec::new();
    let mut caller_tests = Vec::new();
    let mut limitations = vec![format!(
        "LSP_UNAVAILABLE for {} ({reason}): callers of `{}` gathered via bounded literal search \
         for `{needle}`; aliased, indirect or dynamic callers are not proven absent",
        query.path, query.leaf
    )];

    if query.leaf.len() < 2 {
        limitations.push(format!(
            "function name `{}` is too short for literal caller search",
            query.leaf
        ));
        return ResolvedCallers {
            source: CallerSource::TextSearchFallback,
            callers,
            caller_tests,
            limitations,
        };
    }

    let search_limit = query.max_callers.saturating_mul(6).clamp(12, 48);
    let collect_side = |side: SourceSide,
                        needle_str: &str,
                        callers: &mut Vec<CodeRef>,
                        caller_tests: &mut Vec<CodeRef>| {
        let hits = snapshot
            .search(side, needle_str, &[], search_limit)
            .unwrap_or_default();
        for hit in hits {
            if is_secret_path(hit.path.as_str()) || hidden.contains(&hit.path) {
                continue;
            }

            let is_self_def = side == SourceSide::Head
                && &hit.path == query.path
                && (query.head_fn.0..=query.head_fn.1).contains(&hit.start_line);
            if is_self_def {
                continue;
            }

            let expanded = expand_window(&hit, snapshot);
            if is_test_ref(&hit, syntax) {
                push_unique(caller_tests, expanded, query.max_callers);
            } else {
                push_unique(callers, expanded, query.max_callers);
            }
        }
    };

    collect_side(SourceSide::Head, &needle, &mut callers, &mut caller_tests);
    if callers.is_empty()
        && let Some(base_leaf) = query.base_leaf.filter(|b| *b != query.leaf && b.len() >= 2)
    {
        let base_needle = format!("{base_leaf}(");
        collect_side(
            SourceSide::DiffBase,
            &base_needle,
            &mut callers,
            &mut caller_tests,
        );
    }

    if callers.is_empty()
        && let Some(base_path) = query.base_path.filter(|p| *p != query.path)
    {
        limitations.push(format!(
            "no HEAD caller matched `{needle}` after rename from {base_path}"
        ));
    }

    ResolvedCallers {
        source: CallerSource::TextSearchFallback,
        callers,
        caller_tests,
        limitations,
    }
}
