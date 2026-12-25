//! Bounded business-invariant review pass (`business_invariant@1`, schema
//! `business_invariant_review`): proposes source-backed invariant mismatch candidates for
//! `state_transition`, `cache_consistency`, and `idempotency` with mandatory dual-anchor
//! linkage (`invariant_source_anchors` + `affected_change_anchors`).

use std::fmt::Write;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::context::{Anchor, Context, side_name};
use super::discovery::{CANDIDATE_OVERFLOW, ContextAsk, Discovered, RejectedDraft, context_asks};
use super::prompt_rules::shared_rules;
use super::prompts::task;
use crate::error_contract::CallerSource;
use crate::invariants::{
    FocusedTestSpec, InvariantDomain, InvariantFacts, InvariantLink, InvariantSettings,
    InvariantVerificationKind,
};
use crate::model::{DataBlock, Prompt};
use crate::{
    Candidate, CandidateId, CandidateOrigin, FindingCategory, RepoPath, Severity, SnapshotReader,
    VerificationStatus, derived_uuid,
};

pub const TEMPLATE: &str = "business_invariant@1";
pub const SCHEMA_NAME: &str = "business_invariant_review";
const MAX_INVARIANT_CANDIDATES: usize = 8;

/// Structured output of the bounded `business_invariant@1` pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BusinessInvariantOutput {
    pub candidates: Vec<InvariantCandidateDraft>,
    pub context_requests: Vec<ContextAsk>,
    pub unresolved_questions: Vec<String>,
}

/// One candidate invariant mismatch requiring both invariant-source and affected-change anchors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InvariantCandidateDraft {
    pub domain: InvariantDomain,
    /// Concise statement of the repository-backed business invariant.
    pub invariant_statement: String,
    /// Anchors into shown spans that establish the invariant (BASE function, state enum,
    /// callee contract, doc comment, or sibling operation).
    #[schemars(length(min = 1))]
    pub invariant_source_anchors: Vec<Anchor>,
    /// Anchors on the reviewed HEAD change that threaten or violate the invariant.
    #[schemars(length(min = 1))]
    pub affected_change_anchors: Vec<Anchor>,
    /// Concrete observable behavioral mismatch (e.g. invalid transition allowed, stale cache
    /// read after mutation, duplicate charge on retry).
    pub observable_mismatch: String,
    pub conditions: Vec<String>,
    pub causal_chain: Vec<String>,
    pub consequences: Vec<String>,
    pub proposed_severity: Severity,
    /// What guard, dedup key, invalidation path, or intentional contract change could refute it.
    pub refutation: String,
    pub evidence_ids: Vec<String>,
    /// Existing test names or file references that cover or should cover this invariant.
    pub existing_test_refs: Vec<String>,
    /// Optional focused functional test specification for opt-in isolated verification.
    #[schemars(required, extend("type" = ["object", "null"]))]
    pub focused_test: Option<FocusedTestSpec>,
}

const INVARIANT_RULES: [&str; 6] = [
    "Review ONLY the three business-invariant domains shown below: state_transition, \
     cache_consistency, and idempotency. Do not report style issues, lints, or generic nits.",
    "Every invariant MUST be backed by repository source shown in the spans (DIFF_BASE function, \
     state enum/type, callee definition or doc comment, sibling cache reader/invalidator, or \
     policy comment). Never invent an undocumented business rule.",
    "Every candidate MUST anchor BOTH invariant_source_anchors (where the invariant comes from) \
     AND affected_change_anchors (where the HEAD change violates or weakens it). A candidate \
     missing either link is discarded.",
    "Name the concrete observable behavioral mismatch: invalid state transition or bypassed \
     guard, stale or mismatched cache key/invalidation after write, or duplicate/non-idempotent \
     side effect under retry or replay.",
    "Check whether HEAD preserves the invariant another way (updated guard, matching cache key \
     invalidation, idempotency key passed to callee, or documented contract update). If preserved, \
     emit no candidate.",
    "Populate existing_test_refs from shown tests when relevant, and include a concise \
     declarative focused_test (setup, action, expected_events) when a targeted check would \
     directly witness the mismatch. Do not write shell commands.",
];

/// Adds a structured business-invariant summary DATA block and cites the derived contract evidence.
pub fn add_invariants(
    context: &mut Context,
    facts: &InvariantFacts,
    paths: &[RepoPath],
    settings: &InvariantSettings,
) {
    context.cite_contract(
        facts.evidence_id(),
        "business-invariant contract evidence (source-backed state transitions, cache consistency \
         and idempotency sources plus existing test correlations, partial)",
    );
    let mut out = String::new();
    let _ = writeln!(
        out,
        "verify_mode={} (no-execution boundary by default unless opted into an admin profile)",
        settings.verify_mode.as_str()
    );
    for case in facts
        .cases
        .iter()
        .filter(|c| paths.is_empty() || paths.iter().any(|p| c.touches(p)))
    {
        let _ = writeln!(
            out,
            "- [{}] `{}` in {} ({:?}): {}",
            case.domain.as_str(),
            case.symbol,
            case.path,
            case.language,
            case.trigger_detail
        );
        for src in &case.sources {
            let _ = writeln!(
                out,
                "  invariant source ({:?}): {} {}:{}-{} — {}",
                src.kind,
                side_name(src.code_ref.side),
                src.code_ref.path,
                src.code_ref.start_line,
                src.code_ref.end_line,
                src.summary
            );
        }
        for test in &case.existing_tests {
            let origin = match test.source {
                CallerSource::Lsp => "LSP",
                CallerSource::TextSearchFallback => "text_search_fallback",
            };
            let ci = test
                .ci_status
                .map_or_else(|| "no matched CI run".into(), |s| format!("CI={s:?}"));
            let url = test
                .ci_job_url
                .as_deref()
                .map_or_else(String::new, |u| format!(" ({u})"));
            let _ = writeln!(
                out,
                "  existing test `{}` at {}:{} ({origin}, {ci}{url})",
                test.name, test.code_ref.path, test.code_ref.start_line
            );
        }
        for limitation in &case.limitations {
            let _ = writeln!(out, "  limitation: {limitation}");
        }
    }
    if facts.truncated_cases > 0 {
        let _ = writeln!(
            out,
            "- {} additional invariant case(s) omitted by invariants.max_cases ({})",
            facts.truncated_cases, settings.max_cases
        );
    }

    context.blocks.push(DataBlock {
        label: "business-invariant cases and source-backed invariant references".into(),
        content: out,
    });
}

/// Builds the bounded `business_invariant@1` prompt.
pub fn prompt(context: &Context, unit_label: &str) -> Prompt {
    let mut data = vec![DataBlock {
        label: "business-invariant review scope".into(),
        content: unit_label.to_owned(),
    }];
    data.extend(context.blocks.iter().cloned());
    Prompt {
        template: TEMPLATE.into(),
        role: "You are the business-invariant reviewer of a code review system. You identify \
               observable behavioral mismatches in state transitions, cache consistency, and \
               idempotency backed by explicit repository sources; a separate blind verifier \
               decides which candidates are confirmed regressions versus unverified hypotheses."
            .into(),
        output_contract: "Reply with one JSON object {\"candidates\": [...], \
            \"context_requests\": [...], \"unresolved_questions\": [...]} matching the schema. \
            Each candidate must provide domain (state_transition, cache_consistency, idempotency), \
            invariant_statement, invariant_source_anchors (>=1), affected_change_anchors (>=1), \
            observable_mismatch, conditions, causal_chain, consequences, proposed_severity, \
            refutation, evidence_ids, existing_test_refs, and focused_test (null or structured \
            scenario {name, domain, invariant_statement, setup, action, expected_events, \
            target_tests}). At most 4 candidates, strongest first."
            .into(),
        rules: {
            let mut rules = shared_rules(context);
            rules.extend(INVARIANT_RULES.map(str::to_owned));
            rules
        },
        task: task(
            "Inspect the changed functions, source-backed invariants, and existing test references \
             below for concrete behavioral mismatches.",
            context,
            "",
        ),
        data,
    }
}

/// Validates `business_invariant@1` drafts: enforces non-empty resolved `invariant_source_anchors`
/// AND non-empty resolved `affected_change_anchors` inside handed-out spans, initializing every
/// accepted candidate with `InvariantVerificationKind::Hypothesis`.
pub fn validate(
    output: BusinessInvariantOutput,
    origin_key: &str,
    context: &Context,
    reader: &dyn SnapshotReader,
) -> Discovered {
    let mut found = Discovered {
        unresolved_questions: super::texts(output.unresolved_questions),
        ..Discovered::default()
    };
    for (i, draft) in output.candidates.into_iter().enumerate() {
        let mut problems = Vec::new();
        if i >= MAX_INVARIANT_CANDIDATES {
            problems.push(format!(
                "{CANDIDATE_OVERFLOW}: more than {MAX_INVARIANT_CANDIDATES} invariant candidates"
            ));
        }

        if draft.invariant_statement.trim().is_empty() {
            problems.push("empty invariant_statement".into());
        }

        if draft.observable_mismatch.trim().is_empty() {
            problems.push("empty observable_mismatch".into());
        }

        let invariant_sources =
            context.anchors(&draft.invariant_source_anchors, reader, &mut problems);
        if invariant_sources.is_empty() {
            problems.push("INVARIANT_SOURCE_MISSING: no resolved invariant_source_anchors".into());
        }

        let affected_changes =
            context.anchors(&draft.affected_change_anchors, reader, &mut problems);
        if affected_changes.is_empty() {
            problems.push("AFFECTED_CHANGE_MISSING: no resolved affected_change_anchors".into());
        }

        let evidence_ids = context.evidence_ids(&draft.evidence_ids, &mut problems);
        if let Some(spec) = &draft.focused_test
            && (spec.name.trim().is_empty()
                || spec.action.trim().is_empty()
                || spec.expected_events.is_empty())
        {
            problems
                .push("focused_test requires non-empty name, action, and expected_events".into());
        }

        let claim = format!(
            "[{}] {} — {}",
            draft.domain.as_str(),
            draft.invariant_statement.trim(),
            draft.observable_mismatch.trim()
        );
        if !problems.is_empty() {
            found.rejected.push(RejectedDraft { claim, problems });
            continue;
        }

        let mut anchors = affected_changes.clone();
        for src in &invariant_sources {
            if !anchors.contains(src) {
                anchors.push(src.clone());
            }
        }

        let consequences = super::texts(draft.consequences);
        let consequences = if consequences.is_empty() {
            vec![draft.observable_mismatch.trim().to_owned()]
        } else {
            consequences
        };
        let link = InvariantLink {
            domain: draft.domain,
            invariant_statement: draft.invariant_statement.trim().to_owned(),
            invariant_sources,
            affected_changes,
            observable_mismatch: draft.observable_mismatch.trim().to_owned(),
            verification_kind: InvariantVerificationKind::Hypothesis,
            existing_tests: super::texts(draft.existing_test_refs),
            focused_test: draft.focused_test,
        };
        found.candidates.push(Candidate {
            id: CandidateId(derived_uuid(&[
                "invariant_candidate",
                origin_key,
                &i.to_string(),
                &claim,
            ])),
            origin: CandidateOrigin::Model,
            category: FindingCategory::Defect,
            proposed_severity: draft.proposed_severity,
            claim,
            causal_chain: super::texts(draft.causal_chain),
            anchors,
            consequences,
            conditions: super::texts(draft.conditions),
            refutation: draft.refutation,
            evidence_ids,
            obligation_ids: Vec::new(),
            preference_ids: Vec::new(),
            verification_status: VerificationStatus::Pending,
            limitations: Vec::new(),
            verdicts: Vec::new(),
            provenance: None,
            cluster_id: None,
            supporters: Vec::new(),
            pre_filter: None,
            invariant: Some(link),
        });
    }
    (found.asks, found.rejected_asks) = context_asks(output.context_requests);
    found
}
