//! Bounded error-contract review pass (`error_contract@1`): compares changed error handlers
//! and fallbacks against BASE enclosing functions, BASE/HEAD docs and relevant callers,
//! keeping lint status, CI status and contract evidence strictly separate.

use std::fmt::Write;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::assess::{AssessmentOutput, AssessmentRecord};
use super::context::Context;
use super::discovery::{CandidateDraft, ContextAsk, DiscoveryOutput};
use super::prompt_rules::{ASSESSMENT_RULES, CANDIDATES_CONTRACT, shared_rules};
use super::prompts::{assessment_fields, criteria_text, obligations_text, task};
use crate::error_contract::{CallerSource, ErrorContractFacts};
use crate::model::{DataBlock, Prompt};
use crate::{BackendStatus, ObligationStatus, PlannedObligation, RepoPath};

pub const TEMPLATE: &str = "error_contract@1";

/// Structured output of the bounded error-contract pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ErrorContractOutput {
    pub assessment: AssessmentOutput,
    pub candidates: Vec<CandidateDraft>,
    pub context_requests: Vec<ContextAsk>,
    /// Specific error-path test(s) needed when evidence is missing or to lock the contract in CI.
    pub error_path_tests: Vec<String>,
}

impl ErrorContractOutput {
    pub fn split(self) -> (AssessmentOutput, DiscoveryOutput, Vec<String>) {
        (
            self.assessment,
            DiscoveryOutput {
                candidates: self.candidates,
                context_requests: self.context_requests,
                unresolved_questions: Vec::new(),
            },
            super::texts(self.error_path_tests),
        )
    }
}

const ERROR_CONTRACT_RULES: [&str; 5] = [
    "Compare each changed error handler or fallback on HEAD against the BASE enclosing function, \
     BASE docs (docstrings, /// comments, JSDoc), HEAD docs and relevant callers.",
    "Keep lint status, CI status and contract evidence separate: clean lint (0 warnings) never \
     proves an error-handling contract is preserved, and green CI proves only that executed paths \
     passed, never that untested error paths propagate as documented.",
    "Intentional documented contract change: when HEAD explicitly updates the function's contract \
     documentation (and callers or return contract where applicable) to specify the new fallback \
     behaviour, or keeps error semantics (such as best-effort teardown in Drop/finally after \
     capturing the primary result), answer SUPPORTED with no candidates.",
    "Contract regression: when HEAD swallows an error or returns a fallback that breaks the BASE \
     contract (BASE docs, BASE propagation or callers) without a documented contract change, \
     answer VIOLATED with a concrete violating_case and propose a DEFECT candidate linked to ob-1 \
     anchored on the offending HEAD handler (and BASE contract span when shown).",
    "Missing evidence: when BASE docs are missing or ambiguous, LSP is unavailable so callers \
     outside the diff are unverified, or CI lacks an error-path test covering the changed branch, \
     answer UNKNOWN and name the specific error-path test needed (function, triggering error or \
     input, expected exception/Err or fallback assertion) in both assessment.missing_inputs and \
     error_path_tests. Always populate error_path_tests for VIOLATED or UNKNOWN verdicts.",
];

/// Builds the bounded `error_contract@1` prompt for `ERROR-CONTRACT`.
pub fn prompt(context: &Context, obligation: &PlannedObligation) -> Prompt {
    Prompt {
        template: TEMPLATE.into(),
        role: "You are the error-contract reviewer of a code review system. You review changed \
               error handlers and fallbacks against base-revision contracts (enclosing function, \
               base docs and callers) while keeping lint status, CI status and contract evidence \
               separate; a separate verifier checks any proposed defect candidates."
            .into(),
        output_contract: format!(
            "Reply with one JSON object {{\"assessment\": {{...}}, \"candidates\": [...], \
             \"context_requests\": [...], \"error_path_tests\": [...]}} matching the schema. \
             assessment has {}. {CANDIDATES_CONTRACT} Link error-contract candidates to ob-1. \
             error_path_tests lists the specific negative/error-path test(s) needed (empty only \
             when SUPPORTED with no remaining gap).",
            assessment_fields("ob-1")
        ),
        rules: {
            let mut rules = shared_rules(context);
            rules.extend(ASSESSMENT_RULES.map(str::to_owned));
            rules.extend(ERROR_CONTRACT_RULES.map(str::to_owned));
            rules
        },
        task: task(
            "Assess ob-1 against the separated lint status, CI status, contract summary and \
             BASE/HEAD spans below.",
            context,
            &format!(
                "# Obligation\n{}\n# Criteria\n{}",
                obligations_text(&[obligation]),
                criteria_text(obligation)
            ),
        ),
        data: context.blocks.clone(),
    }
}

/// Adds three strictly separate DATA blocks (lint status, CI status, contract evidence) and
/// labels the derived `EvidenceKind::Contract` id in `# Evidence ids`.
pub fn add_channels(context: &mut Context, facts: &ErrorContractFacts, paths: &[RepoPath]) {
    context.cite_contract(
        facts.evidence_id(),
        "error-handling contract evidence (BASE docs/function vs HEAD change and callers, \
         partial; separate from lint and CI)",
    );
    context.blocks.push(DataBlock {
        label: "lint status (pinned linters; separate from contract evidence — clean lint does \
                not verify error-propagation contracts)"
            .into(),
        content: render_lint_channel(facts),
    });
    context.blocks.push(DataBlock {
        label: "CI status (imported reports; separate from contract evidence — green CI proves \
                only executed paths passed, not untested error paths)"
            .into(),
        content: render_ci_channel(facts),
    });
    context.blocks.push(DataBlock {
        label: "error-handling contract evidence (BASE enclosing function, BASE/HEAD docs and \
                bounded callers; separate from lint and CI)"
            .into(),
        content: render_contract_channel(facts, paths),
    });
}

fn render_lint_channel(facts: &ErrorContractFacts) -> String {
    if facts.lint_status.is_empty() {
        return "none ran (either --semantic off or no pinned linter applied); lint absence is not \
                contract evidence\n"
            .into();
    }

    let mut out = String::new();
    for item in &facts.lint_status {
        let status = match item.status {
            BackendStatus::Ready => "READY",
            BackendStatus::Unsupported => "UNSUPPORTED",
            BackendStatus::Failed => "FAILED",
        };
        let _ = writeln!(
            out,
            "- {} [{status}]: {} on changed lines ({} total) — {}",
            item.linter, item.changed_line_diagnostics, item.total_diagnostics, item.summary
        );
    }
    out
}

fn render_ci_channel(facts: &ErrorContractFacts) -> String {
    if facts.ci_status.is_empty() {
        return "no CI reports imported for this run\n".into();
    }

    let mut out = String::new();
    for item in &facts.ci_status {
        let binding = if item.head_bound {
            "HEAD-bound"
        } else {
            "STALE/UNBOUND"
        };
        let _ = writeln!(
            out,
            "- {} ({:?}, {binding}): passed={}, failed={}, errored={}, skipped={}, \
             diagnostics={} — {}",
            item.report,
            item.format,
            item.tests_passed,
            item.tests_failed,
            item.tests_errored,
            item.tests_skipped,
            item.diagnostics,
            item.summary
        );
    }
    out
}

fn render_contract_channel(facts: &ErrorContractFacts, paths: &[RepoPath]) -> String {
    let mut out = String::new();
    for case in facts
        .cases
        .iter()
        .filter(|c| paths.is_empty() || paths.iter().any(|p| c.touches(p)))
    {
        let docs_state = match (&case.base_docs, &case.head_docs, case.docs_changed) {
            (Some(b), Some(_), true) => format!(
                "BASE docs lines {}-{} (mentions_errors={}) -> HEAD docs UPDATED",
                b.code_ref.start_line, b.code_ref.end_line, b.mentions_errors
            ),
            (Some(b), Some(_), false) => format!(
                "BASE docs lines {}-{} (mentions_errors={}) -> HEAD docs UNCHANGED",
                b.code_ref.start_line, b.code_ref.end_line, b.mentions_errors
            ),
            (Some(b), None, _) => format!(
                "BASE docs lines {}-{} (mentions_errors={}) -> REMOVED on HEAD",
                b.code_ref.start_line, b.code_ref.end_line, b.mentions_errors
            ),
            (None, Some(h), _) => format!(
                "no BASE docs -> HEAD docs added lines {}-{}",
                h.code_ref.start_line, h.code_ref.end_line
            ),
            (None, None, _) => "none on BASE or HEAD".into(),
        };
        let caller_mode = match case.caller_source {
            CallerSource::Lsp => "LSP",
            CallerSource::TextSearchFallback => "text_search_fallback (LSP unavailable)",
        };
        let _ = writeln!(
            out,
            "- `{}` in {} ({:?}): {} trigger(s), docs: {docs_state}, callers: {} production / {} \
             test via {caller_mode}",
            case.symbol,
            case.path,
            case.language,
            case.triggers.len(),
            case.callers.len(),
            case.caller_tests.len(),
        );
        for removed in &case.base_propagation_removed {
            let _ = writeln!(out, "  base propagation change: {removed}");
        }
        for limitation in &case.limitations {
            let _ = writeln!(out, "  limitation: {limitation}");
        }
        let _ = writeln!(
            out,
            "  baseline error-path test needed: {}",
            case.suggested_error_test
        );
    }
    if facts.truncated_functions > 0 {
        let _ = writeln!(
            out,
            "- {} additional triggered function(s) omitted by error_contracts.max_functions",
            facts.truncated_functions
        );
    }

    if out.is_empty() {
        out.push_str("no triggered functions in this chunk\n");
    }

    out
}

/// Ensures an `UNKNOWN` `ERROR-CONTRACT` assessment names the specific error-path test(s) needed.
pub fn enrich_unknown(
    mut record: AssessmentRecord,
    model_tests: &[String],
    fallback_tests: &[String],
) -> AssessmentRecord {
    let chosen: Vec<&str> = if model_tests.is_empty() {
        fallback_tests.iter().map(String::as_str).collect()
    } else {
        model_tests.iter().map(String::as_str).collect()
    };
    if chosen.is_empty() {
        return record;
    }

    if let ObligationStatus::Unknown {
        next_evidence_needed,
        ..
    } = &mut record.assessment.status
    {
        for test in &chosen {
            if !next_evidence_needed.contains(*test) {
                if !next_evidence_needed.is_empty() {
                    next_evidence_needed.push_str("; ");
                }

                next_evidence_needed.push_str(test);
            }
        }
        for test in chosen {
            if !record.missing_inputs.iter().any(|m| m.contains(test)) {
                record.missing_inputs.push(test.to_owned());
            }
        }
    }

    record
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::assess::ProposedStatus;
    use crate::{Assessment, ObligationId, derived_uuid};

    #[test]
    fn enrich_unknown_appends_specific_error_path_test() {
        let record = AssessmentRecord {
            obligation_id: ObligationId(derived_uuid(&["ob", "ec"])),
            rule_id: "ERROR-CONTRACT".into(),
            proposed_status: Some(ProposedStatus::Unknown),
            criteria: Vec::new(),
            rationale: "callers unverified without LSP".into(),
            missing_inputs: Vec::new(),
            problems: Vec::new(),
            assessment: Assessment {
                rule_id: "ERROR-CONTRACT".into(),
                status: ObligationStatus::Unknown {
                    reason_code: "MODEL_UNKNOWN".into(),
                    next_evidence_needed: "missing caller coverage".into(),
                },
                evidence_ids: Vec::new(),
                limitations: Vec::new(),
                triggering_conditions: Vec::new(),
            },
        };
        let fallback = vec![
            "Add an error-path test for `parse` in `src/parse.py` asserting pytest.raises(ValueError)".into(),
        ];
        let enriched = enrich_unknown(record, &[], &fallback);
        match &enriched.assessment.status {
            ObligationStatus::Unknown {
                next_evidence_needed,
                ..
            } => {
                assert!(next_evidence_needed.contains("pytest.raises(ValueError)"));
                assert!(next_evidence_needed.contains("missing caller coverage"));
            }
            other => panic!("expected Unknown, got {other:?}"),
        }
        assert_eq!(enriched.missing_inputs, fallback);
    }
}
