//! Bounded business-invariant source spans for the `ContextBroker`.

use super::Priority;
use super::build::{Candidate, file_for};
use super::observations::push_gap;
use crate::invariants::{InvariantCase, InvariantFacts, InvariantSourceKind};
use crate::{CodeRef, Completeness, DiffManifest, EvidenceId, RepoPath};

/// Attaches bounded source-backed spans from `InvariantFacts` for files touched by the unit:
/// `DIFF_BASE`/`HEAD` functions and state/callee/doc invariant sources join at `Required` or
/// `Refuting` priority; sibling operations and existing tests join as `Supporting`.
pub(super) fn invariants(
    facts: &InvariantFacts,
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
    case: &InvariantCase,
    evidence: Option<EvidenceId>,
    out: &mut Vec<Candidate>,
    gaps: &mut Vec<String>,
) {
    let domain = case.domain.as_str();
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
            format!(
                "business-invariant ({domain}) base function `{}`",
                case.symbol
            ),
        );
    }

    if let Some(r) = &case.head_function {
        push(
            r,
            Priority::Required,
            format!(
                "business-invariant ({domain}) head function `{}`",
                case.symbol
            ),
        );
    }

    for r in &case.affected_change {
        push(
            r,
            Priority::Refuting,
            format!(
                "business-invariant ({domain}) affected change in `{}`: {}",
                case.symbol, case.trigger_detail
            ),
        );
    }

    for source in &case.sources {
        let priority = match source.kind {
            InvariantSourceKind::BaseFunction
            | InvariantSourceKind::StateDefinition
            | InvariantSourceKind::CalleeContract
            | InvariantSourceKind::DocContract
            | InvariantSourceKind::PolicyContract => Priority::Refuting,
            InvariantSourceKind::SiblingOperation => Priority::Supporting,
        };
        push(
            &source.code_ref,
            priority,
            format!(
                "business-invariant ({domain}) source ({:?}): {}",
                source.kind, source.summary
            ),
        );
    }

    for test in &case.existing_tests {
        let ci = test
            .ci_status
            .map_or_else(String::new, |s| format!(" [CI: {s:?}]"));
        push(
            &test.code_ref,
            Priority::Supporting,
            format!(
                "business-invariant ({domain}) existing test `{}`{ci}",
                test.name
            ),
        );
    }

    for limitation in &case.limitations {
        push_gap(gaps, limitation.clone());
    }
}
