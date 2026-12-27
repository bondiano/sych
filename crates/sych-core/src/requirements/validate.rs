//! Deterministic citation resolution, status downgrading, and anti-hallucination validation
//! for `#363` task requirements checks.

use std::collections::BTreeMap;

use crate::analysis::Context;
use crate::{Redactor, SchemaVersion, SnapshotReader, SourceSide};

use super::prompt::{RequirementItemDraft, RequirementsDraft};
use super::{
    RequirementAssessmentRow, RequirementStatus, RequirementsDocument, RequirementsReport,
};

pub const REASON_UNVALIDATED_CITATION: &str = "UNVALIDATED_CITATION";
pub const REASON_CONTEXT_TRUNCATED: &str = "CONTEXT_TRUNCATED";
pub const REASON_BUDGET_EXHAUSTED: &str = "BUDGET_EXHAUSTED";
pub const REASON_EVIDENCE_UNAVAILABLE: &str = "EVIDENCE_UNAVAILABLE";
pub const REASON_MODEL_UNAVAILABLE: &str = "MODEL_UNAVAILABLE";
pub const REASON_OMITTED_BY_MODEL: &str = "OMITTED_BY_MODEL";

/// Environmental and budget flags supplied by the engine so validation never blames the PR
/// with `MISSING` when evidence was cut off or unavailable.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ValidationFlags {
    pub context_truncated: bool,
    pub budget_exhausted: bool,
    pub model_unavailable: bool,
    pub gaps: Vec<String>,
}

/// Merges Round-2 follow-up items onto Round-1 items, replacing only criteria re-evaluated in Round 2.
#[must_use]
pub fn merge_followup_draft(
    mut round1: RequirementsDraft,
    round2: RequirementsDraft,
) -> RequirementsDraft {
    let mut by_id: BTreeMap<String, RequirementItemDraft> = round1
        .items
        .drain(..)
        .map(|item| (item.criterion_id.clone(), item))
        .collect();
    for item in round2.items {
        by_id.insert(item.criterion_id.clone(), item);
    }
    RequirementsDraft {
        items: by_id.into_values().collect(),
        context_requests: Vec::new(),
    }
}

/// Deterministically validates `draft` against `doc`, `context`, and `reader`, guaranteeing:
/// - Unstated/invented criterion IDs are dropped and never reported as `MISSING`.
/// - Every `Anchor` and `EvidenceId` is verified against the handed-out `Context`; fabricated or
///   out-of-range references are dropped and recorded in `dropped_citations`.
/// - `MET` and `PARTIAL` require at least one validated `HEAD` anchor or validated evidence ID;
///   otherwise they are downgraded to `CHECK_MANUALLY` (`UNVALIDATED_CITATION`).
/// - `MISSING` without concrete validated `HEAD` evidence when context was truncated, budget
///   exhausted, or evidence unavailable is downgraded to `CHECK_MANUALLY` with an explicit reason.
/// - Every parsed criterion in `doc.criteria` produces exactly one row in exact source order.
#[must_use]
pub fn validate_requirements_draft(
    doc: &RequirementsDocument,
    draft: Option<RequirementsDraft>,
    context: &Context,
    reader: &dyn SnapshotReader,
    flags: &ValidationFlags,
    redactor: &Redactor,
) -> RequirementsReport {
    let known_ids: BTreeMap<&str, usize> = doc
        .criteria
        .iter()
        .enumerate()
        .map(|(idx, c)| (c.id.as_str(), idx))
        .collect();

    let mut dropped_citations = Vec::new();
    let mut by_id: BTreeMap<String, RequirementItemDraft> = BTreeMap::new();
    if let Some(draft) = draft {
        for item in draft.items {
            if !known_ids.contains_key(item.criterion_id.as_str()) {
                dropped_citations.push(format!(
                    "ignored unstated criterion `{}` not present in {}",
                    item.criterion_id, doc.source_label
                ));
                continue;
            }

            by_id.entry(item.criterion_id.clone()).or_insert(item);
        }
    }

    let mut rows = Vec::with_capacity(doc.criteria.len());
    for criterion in &doc.criteria {
        let row = match by_id.remove(&criterion.id) {
            Some(item) => validate_item(
                criterion,
                item,
                context,
                reader,
                flags,
                &mut dropped_citations,
            ),
            None => missing_item_row(criterion, flags),
        };
        rows.push(row);
    }

    let mut gaps = flags.gaps.clone();
    if let Some(note) = &doc.truncation_note
        && !gaps.iter().any(|g| g == note)
    {
        gaps.push(note.clone());
    }

    RequirementsReport {
        schema_version: SchemaVersion,
        document_sha256: doc.document_sha256.clone(),
        source_label: doc.source_label.clone(),
        criteria_count: doc.criteria.len(),
        truncated: doc.truncated,
        truncation_note: doc.truncation_note.clone(),
        rows,
        dropped_citations,
        gaps,
    }
    .clean(redactor)
}

fn validate_item(
    criterion: &super::RequirementCriterion,
    item: RequirementItemDraft,
    context: &Context,
    reader: &dyn SnapshotReader,
    flags: &ValidationFlags,
    dropped_citations: &mut Vec<String>,
) -> RequirementAssessmentRow {
    let mut local_problems = Vec::new();
    let resolved_anchors = context.anchors(&item.anchors, reader, &mut local_problems);
    let resolved_evidence = context.evidence_ids(&item.evidence_ids, &mut local_problems);
    for problem in local_problems {
        dropped_citations.push(format!("{}: {problem}", criterion.id));
    }

    let has_head_anchor = resolved_anchors.iter().any(|a| a.side == SourceSide::Head);
    let mut status = item.status;
    let mut rationale = item.rationale;
    let mut remaining_question = non_empty(item.remaining_question);
    let mut manual_reason = non_empty(item.manual_reason);

    match status {
        RequirementStatus::Met | RequirementStatus::Partial => {
            // Implementation claims require at least one validated HEAD code anchor (or verified
            // evidence); BASE-only anchors cannot prove that HEAD implements a requirement.
            let head_anchors: Vec<_> = resolved_anchors
                .iter()
                .filter(|a| a.side == SourceSide::Head)
                .cloned()
                .collect();
            if head_anchors.is_empty() && resolved_evidence.is_empty() {
                if !resolved_anchors.is_empty() && !has_head_anchor {
                    dropped_citations.push(format!(
                        "{}: anchor(s) referenced BASE/TARGET_TIP instead of HEAD",
                        criterion.id
                    ));
                }

                status = RequirementStatus::CheckManually;
                manual_reason = Some(REASON_UNVALIDATED_CITATION.into());
                if remaining_question.is_none() {
                    remaining_question = Some(
                        "No validated HEAD code reference or evidence supported this claim; verify manually."
                            .into(),
                    );
                }

                if rationale.trim().is_empty() {
                    rationale = "Model claim lacked a validated HEAD citation.".into();
                }
            }
        }
        RequirementStatus::Missing => {
            let insufficient =
                flags.context_truncated || flags.budget_exhausted || flags.model_unavailable;
            if insufficient && !has_head_anchor {
                status = RequirementStatus::CheckManually;
                let reason = if flags.budget_exhausted {
                    REASON_BUDGET_EXHAUSTED
                } else if flags.context_truncated {
                    REASON_CONTEXT_TRUNCATED
                } else {
                    REASON_EVIDENCE_UNAVAILABLE
                };
                manual_reason = Some(reason.into());
                if remaining_question.is_none() {
                    remaining_question = Some(format!(
                        "Could not confirm omission because {reason}; verify manually."
                    ));
                }
            } else if !has_head_anchor && resolved_evidence.is_empty() && context.spans() == 0 {
                status = RequirementStatus::CheckManually;
                manual_reason = Some(REASON_EVIDENCE_UNAVAILABLE.into());
                if remaining_question.is_none() {
                    remaining_question = Some(
                        "No HEAD code spans were available to confirm an omission; verify manually."
                            .into(),
                    );
                }
            }
        }
        RequirementStatus::CheckManually => {
            if manual_reason.is_none() {
                manual_reason = Some(if flags.budget_exhausted {
                    REASON_BUDGET_EXHAUSTED.into()
                } else if flags.context_truncated {
                    REASON_CONTEXT_TRUNCATED.into()
                } else {
                    "MANUAL_VERIFICATION_REQUIRED".into()
                });
            }
        }
    }

    let anchors = if matches!(status, RequirementStatus::Met | RequirementStatus::Partial) {
        resolved_anchors
            .into_iter()
            .filter(|a| a.side == SourceSide::Head)
            .collect()
    } else {
        resolved_anchors
    };

    RequirementAssessmentRow {
        criterion_id: criterion.id.clone(),
        source_lines: criterion.source_lines,
        text: criterion.text.clone(),
        status,
        rationale,
        anchors,
        evidence_ids: resolved_evidence,
        remaining_question,
        manual_reason,
        runtime_check: None,
    }
}

fn missing_item_row(
    criterion: &super::RequirementCriterion,
    flags: &ValidationFlags,
) -> RequirementAssessmentRow {
    let (reason, rationale) = if flags.budget_exhausted {
        (
            REASON_BUDGET_EXHAUSTED,
            "Requirements pass stopped due to run budget limit before evaluating this criterion.",
        )
    } else if flags.model_unavailable {
        (
            REASON_MODEL_UNAVAILABLE,
            "No model response was available to evaluate this criterion.",
        )
    } else if flags.context_truncated {
        (
            REASON_CONTEXT_TRUNCATED,
            "Context was truncated before this criterion could be verified.",
        )
    } else {
        (
            REASON_OMITTED_BY_MODEL,
            "The model omitted this criterion from its response.",
        )
    };
    RequirementAssessmentRow {
        criterion_id: criterion.id.clone(),
        source_lines: criterion.source_lines,
        text: criterion.text.clone(),
        status: RequirementStatus::CheckManually,
        rationale: rationale.into(),
        anchors: Vec::new(),
        evidence_ids: Vec::new(),
        remaining_question: Some(
            "Verify this requirement manually against the HEAD change.".into(),
        ),
        manual_reason: Some(reason.into()),
        runtime_check: None,
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.and_then(|s| (!s.trim().is_empty()).then_some(s))
}
