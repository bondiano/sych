//! Existing test discovery and correlation with matched head-bound `#288` CI test results.

use sych_core::error_contract::CallerSource;
use sych_core::invariants::ExistingTestRef;
use sych_core::{
    BackendStatus, CiCheckOutcome, CiCheckRun, CiFacts, CiMatchStatus, CodeRef, PathClass,
    QueryStatus, RepoPath, SemanticFacts, SnapshotReader, SourceSide, SyntaxFacts, SyntaxKind,
    TestStatus, classify, is_secret_path,
};

use super::span::expand_hit;
use crate::git::LocalSnapshot;

pub(super) struct TestLookupInput<'a> {
    pub snapshot: &'a LocalSnapshot,
    pub path: &'a RepoPath,
    pub leaf: &'a str,
    pub symbol: &'a str,
    pub head_fn: (u32, u32),
    pub semantic: &'a [SemanticFacts],
    pub syntax: &'a [SyntaxFacts],
    pub ci: &'a [CiFacts],
    pub ci_checks: &'a [CiCheckRun],
    pub max_tests: usize,
}

/// Finds existing repository tests referencing `symbol`/`leaf` via LSP (falling back to bounded
/// literal search in test files) and correlates each with matched head-bound `#288` CI tests.
pub(super) fn lookup_existing_tests(
    input: &TestLookupInput<'_>,
) -> (Vec<ExistingTestRef>, Vec<String>) {
    let mut tests = Vec::new();
    let mut limitations = Vec::new();

    if let Some(lsp_refs) = lsp_test_refs(input) {
        for r in lsp_refs {
            push_test(input, &mut tests, r, CallerSource::Lsp);
        }
    } else {
        limitations.push(format!(
            "LSP unavailable for {}; existing tests for `{}` found via bounded literal search",
            input.path, input.symbol
        ));
    }

    if tests.len() < input.max_tests && input.leaf.len() >= 2 {
        let needle = format!("{}(", input.leaf);
        let hits = input
            .snapshot
            .search(SourceSide::Head, &needle, &[], 24)
            .unwrap_or_default();
        let hidden = input.snapshot.manifest.hidden_paths();
        for hit in hits {
            if tests.len() >= input.max_tests {
                break;
            }

            if is_secret_path(hit.path.as_str())
                || hidden.contains(&hit.path)
                || !is_test_ref(&hit, input.syntax)
            {
                continue;
            }

            let expanded = expand_hit(input.snapshot, &hit, 4, 6, 40).unwrap_or(hit);
            push_test(
                input,
                &mut tests,
                expanded,
                CallerSource::TextSearchFallback,
            );
        }
    }

    if tests.is_empty() {
        limitations.push(format!(
            "no existing test referencing `{}` was found in the snapshot",
            input.symbol
        ));
    }

    (tests, limitations)
}

fn lsp_test_refs(input: &TestLookupInput<'_>) -> Option<Vec<CodeRef>> {
    let facts = input.semantic.iter().find(|f| {
        f.side == SourceSide::Head
            && f.status == BackendStatus::Ready
            && f.query_scope.iter().any(|p| p == input.path.as_str())
    })?;
    let sym = facts.symbols.iter().find(|s| {
        &s.definition.path == input.path
            && s.definition.start_line <= input.head_fn.1
            && input.head_fn.0 <= s.definition.end_line
    })?;
    if sym.callers.status != QueryStatus::Answered && sym.references.status != QueryStatus::Answered
    {
        return None;
    }

    let refs = sym
        .callers
        .refs
        .iter()
        .chain(&sym.references.refs)
        .filter(|r| *r != &sym.definition && is_test_ref(r, input.syntax))
        .cloned()
        .collect();
    Some(refs)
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

fn push_test(
    input: &TestLookupInput<'_>,
    out: &mut Vec<ExistingTestRef>,
    code_ref: CodeRef,
    source: CallerSource,
) {
    if out.len() >= input.max_tests {
        return;
    }

    let dup = out.iter().any(|existing| {
        existing.code_ref.path == code_ref.path
            && existing.code_ref.start_line <= code_ref.end_line
            && code_ref.start_line <= existing.code_ref.end_line
    });
    if dup {
        return;
    }

    let name = test_name_near(input.snapshot, &code_ref)
        .unwrap_or_else(|| format!("{}:{}", code_ref.path, code_ref.start_line));
    let (ci_status, ci_job_url) = correlate_ci(&name, &code_ref.path, input.ci, input.ci_checks);
    out.push(ExistingTestRef {
        name,
        code_ref,
        source,
        ci_status,
        ci_job_url,
    });
}

fn test_name_near(snapshot: &LocalSnapshot, r: &CodeRef) -> Option<String> {
    let start = r.start_line.saturating_sub(10).max(1);
    let span = snapshot
        .code_ref(r.side, &r.path, start, r.end_line)
        .and_then(|c| snapshot.read_span(&c))
        .ok()?;
    for line in span.text.lines().rev() {
        let t = line.trim();
        for prefix in ["fn ", "async fn ", "func ", "def "] {
            if let Some(rest) = t.strip_prefix(prefix)
                && let Some(ident) = rest.split(['(', '<', ' ']).next()
                && !ident.is_empty()
            {
                return Some(ident.to_owned());
            }
        }
        for call in ["test(", "it("] {
            if let Some(rest) = t.strip_prefix(call)
                && let Some(quote) = rest.chars().next().filter(|&c| c == '\'' || c == '"')
                && let Some(name) = rest[1..].split(quote).next()
                && !name.is_empty()
            {
                return Some(name.to_owned());
            }
        }
    }
    None
}

/// Correlates a discovered test with matched, head-bound `#288` CI test outcomes.
/// Unmatched, stale, or skipped CI checks are never treated as passing coverage.
fn correlate_ci(
    test_name: &str,
    test_path: &RepoPath,
    ci: &[CiFacts],
    ci_checks: &[CiCheckRun],
) -> (Option<TestStatus>, Option<String>) {
    let name_lower = test_name.to_ascii_lowercase();
    let path_str = test_path.as_str();

    for report in ci.iter().filter(|r| r.head_bound()) {
        for test in &report.tests {
            let matches_name = test.name.to_ascii_lowercase().contains(&name_lower)
                || name_lower.contains(&test.name.to_ascii_lowercase());
            let matches_file = test
                .file
                .as_deref()
                .is_some_and(|f| path_str.ends_with(f) || f.ends_with(path_str));
            if matches_name || matches_file {
                return (Some(test.status), report.job_url());
            }
        }
    }

    for check in ci_checks
        .iter()
        .filter(|c| c.match_status == CiMatchStatus::Matched)
    {
        let status = match check.outcome {
            CiCheckOutcome::Passed => Some(TestStatus::Passed),
            CiCheckOutcome::Failed => Some(TestStatus::Failed),
            _ => None,
        };
        if let Some(status) = status
            && check.name.to_ascii_lowercase().contains("test")
        {
            return (Some(status), check.safe_job_url());
        }
    }

    (None, None)
}
