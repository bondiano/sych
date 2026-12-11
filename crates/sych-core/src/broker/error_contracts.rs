//! Bounded error-handling contract observations for the `ContextBroker`.

use super::Priority;
use super::build::{Candidate, file_for};
use super::observations::push_gap;
use crate::error_contract::{CallerSource, ErrorContractCase, ErrorContractFacts};
use crate::{CodeRef, Completeness, DiffManifest, EvidenceId, RepoPath};

/// Bounded error-handling contract spans: BASE/HEAD enclosing functions and docs are required,
/// AST triggers refute, and callers/tests support; limitations (including unavailable LSP) go to gaps.
pub(super) fn error_contracts(
    facts: &ErrorContractFacts,
    path: &RepoPath,
    manifest: &DiffManifest,
    out: &mut Vec<Candidate>,
    gaps: &mut Vec<String>,
) {
    let Some(file) = file_for(manifest, path) else {
        return;
    };
    let names: Vec<&RepoPath> = file.old.iter().chain(&file.new).map(|s| &s.path).collect();
    let evidence = Some(facts.evidence_id());
    let mut matched = false;
    for case in facts
        .cases
        .iter()
        .filter(|c| names.iter().any(|p| c.touches(p)))
    {
        matched = true;
        push_case(case, evidence, out, gaps);
    }
    if matched {
        for limitation in &facts.limitations {
            push_gap(gaps, limitation.clone());
        }
    }
}

fn push_case(
    case: &ErrorContractCase,
    evidence: Option<EvidenceId>,
    out: &mut Vec<Candidate>,
    gaps: &mut Vec<String>,
) {
    let mut push = |r: &CodeRef, priority: Priority, reason: String| {
        out.push(Candidate {
            side: r.side,
            path: r.path.clone(),
            start: r.start_line,
            end: r.end_line,
            priority,
            reason,
            evidence,
            completeness: Completeness::Partial,
            link: None,
        });
    };
    if let Some(r) = &case.base_function {
        push(
            r,
            Priority::Required,
            format!("error-contract base enclosing function `{}`", case.symbol),
        );
    }

    if let Some(r) = &case.head_function {
        push(
            r,
            Priority::Required,
            format!("error-contract head enclosing function `{}`", case.symbol),
        );
    }

    if let Some(doc) = &case.base_docs {
        let suffix = if doc.mentions_errors {
            " (mentions errors)"
        } else {
            ""
        };
        push(
            &doc.code_ref,
            Priority::Required,
            format!("error-contract base docs of `{}`{suffix}", case.symbol),
        );
    }

    if let Some(doc) = &case.head_docs {
        let suffix = if case.docs_changed { " (changed)" } else { "" };
        push(
            &doc.code_ref,
            Priority::Required,
            format!("error-contract head docs of `{}`{suffix}", case.symbol),
        );
    }

    for trigger in &case.triggers {
        let kind = serde_json::to_value(trigger.kind).unwrap_or_default();
        push(
            &trigger.code_ref,
            Priority::Refuting,
            format!(
                "error-contract trigger {} in `{}`: {}",
                kind.as_str().unwrap_or_default(),
                case.symbol,
                trigger.detail
            ),
        );
    }
    let source = match case.caller_source {
        CallerSource::Lsp => "LSP",
        CallerSource::TextSearchFallback => "text search fallback, LSP unavailable",
    };
    for caller in &case.callers {
        push(
            caller,
            Priority::Supporting,
            format!("error-contract caller of `{}` ({source})", case.symbol),
        );
    }
    for test in &case.caller_tests {
        push(
            test,
            Priority::Supporting,
            format!(
                "error-contract test referencing `{}` ({source})",
                case.symbol
            ),
        );
    }
    for limitation in &case.limitations {
        push_gap(gaps, limitation.clone());
    }
}
