//! Candidate verification: every candidate ends CONFIRMED, REJECTED or
//! UNRESOLVED, and only a confirmed one with an admissible basis becomes a finding.

mod finding;
mod merge;
pub use merge::merge_overlapping;

use std::collections::BTreeMap;
use std::mem;

use finding::{change, finding};
use merge::absorb_duplicate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::context::{Anchor, Context};
use super::discovery::ContextAsk;
use super::history::PriorFindingSummary;
use crate::revision_link::{
    PriorAdviceClaim, PriorSuggestionRef, RevisionLinkRejection, UNLINKED_PRIOR_PREFIX,
    validate_revision_link,
};
use crate::{
    Candidate, CodeRef, EvidenceId, Finding, FindingCategory, ObligationId, Severity,
    SnapshotReader, Support, VerdictRecord, VerificationStatus,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Verdict {
    Confirmed,
    Rejected,
    Unresolved,
}

impl From<Verdict> for VerificationStatus {
    fn from(verdict: Verdict) -> Self {
        match verdict {
            Verdict::Confirmed => Self::Confirmed,
            Verdict::Rejected => Self::Rejected,
            Verdict::Unresolved => Self::Unresolved,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VerifyOutput {
    pub verdicts: Vec<CandidateVerdict>,
    /// Code a verdict needs and the spans do not show; answered once, then the unresolved
    /// candidates are verified again.
    pub context_requests: Vec<ContextAsk>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CandidateVerdict {
    /// `cand-N` from the task.
    pub candidate_id: String,
    pub verdict: Verdict,
    pub category: FindingCategory,
    pub severity: Severity,
    pub support: Support,
    pub title: String,
    /// One or two sentences; conditions and consequence are the candidate's.
    pub explanation: String,
    /// For `STATIC_TRACE`: one anchor per step from the change to the consequence.
    pub anchors: Vec<Anchor>,
    pub evidence_ids: Vec<String>,
    /// Wrappers, guards, recovery paths or intentional changes that were looked for.
    pub alternatives_checked: Vec<String>,
    pub suggested_action: String,
    pub validation_expectation: String,
    pub limitations: Vec<String>,
    /// The full new text of anchored HEAD lines when the fix is local and shown, else null.
    /// Strict structured outputs need it listed as required; serde still reads a missing one.
    #[schemars(required, extend("type" = ["object", "null"]))]
    pub suggested_change: Option<ProposedChange>,
    /// External library, ORM, framework, SQL dialect or protocol behaviours assumed from memory
    /// rather than shown in the repository spans; any non-empty entry prevents `CONFIRMED`.
    pub unverified_external_assumptions: Vec<String>,
    /// Earlier candidate id (`cand-M`) in this batch describing the exact same underlying defect,
    /// when both are `CONFIRMED`; null otherwise.
    /// Strict structured outputs need it listed as required; serde still reads a missing one.
    #[schemars(required, extend("type" = ["string", "null"]))]
    pub same_defect_as: Option<String>,
    /// Relationship to a prior Sych suggestion shown in the prior-revision block; null otherwise.
    /// Strict structured outputs need it listed as required; serde still reads a missing one.
    #[schemars(required, extend("type" = ["object", "null"]))]
    pub prior_advice: Option<PriorAdviceClaim>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProposedChange {
    pub anchor: Anchor,
    pub replacement: String,
}

/// Verified candidates and the findings among them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verified {
    pub candidates: Vec<Candidate>,
    pub findings: Vec<Finding>,
}

/// Locations an existing diagnostic already reports; overlap is not novelty.
pub type KnownDiagnostics<'a> = &'a [CodeRef];

/// Planned obligations with their rule ids, so confirmed obligation-linked candidates keep `rule_id`.
pub type ObligationRules<'a> = &'a [(ObligationId, &'a str)];

fn overlaps(a: &CodeRef, b: &CodeRef) -> bool {
    a.side == b.side && a.path == b.path && a.start_line <= b.end_line && b.start_line <= a.end_line
}

/// Whether `verdict` may confirm a finding; the problem otherwise.
fn admissible(
    candidate: &Candidate,
    verdict: &CandidateVerdict,
    anchors: &[CodeRef],
    evidence_ids: &[EvidenceId],
    context: &Context,
) -> Result<(), String> {
    if anchors.is_empty() {
        return Err("no anchor in the shown spans".into());
    }

    if let Some(inv) = &candidate.invariant {
        if inv.invariant_sources.is_empty() {
            return Err(
                "INVARIANT_SOURCE_MISSING: business-invariant finding needs at least one \
                 resolved invariant_source anchor"
                    .into(),
            );
        }

        if inv.affected_changes.is_empty() {
            return Err(
                "AFFECTED_CHANGE_MISSING: business-invariant finding needs at least one \
                 resolved affected_change anchor"
                    .into(),
            );
        }
    }

    if verdict
        .unverified_external_assumptions
        .iter()
        .any(|a| !a.trim().is_empty())
    {
        return Err(
            "EXTERNAL_BEHAVIOR_UNVERIFIED: confirmation depends on unshown external library, \
             ORM, framework, dialect or protocol behaviour"
                .into(),
        );
    }

    let preference = matches!(
        verdict.category,
        FindingCategory::Nit | FindingCategory::Improvement
    );
    if !candidate.preference_ids.is_empty() && candidate.obligation_ids.is_empty() {
        if !preference {
            return Err("a preference candidate must be a NIT or IMPROVEMENT".into());
        }

        if verdict.severity > Severity::Low {
            return Err("a nit or improvement is at most LOW".into());
        }

        if verdict.support != Support::Preference {
            return Err("a preference candidate needs PREFERENCE support".into());
        }
    }

    if preference && verdict.severity > Severity::Low {
        return Err("a nit or improvement is at most LOW".into());
    }

    match verdict.support {
        Support::ExecutedCounterexample
            if context.cites_executed_counterexample(evidence_ids) =>
        {
            Ok(())
        }
        Support::ExecutedCounterexample if context.has_any_executed_counterexample() => Err(
            "EXECUTED_COUNTEREXAMPLE_UNGROUNDED: EXECUTED_COUNTEREXAMPLE must cite the \
             isolated failing test evidence id"
                .into(),
        ),
        Support::ExecutedCounterexample => {
            Err("nothing was executed, so an executed counterexample cannot be the basis".into())
        }
        Support::Preference if !preference => {
            Err("a preference cannot support a defect or rule violation".into())
        }
        // A reproducible scenario or a concrete trace, never model agreement.
        _ if verdict.severity >= Severity::High
            && (verdict.support != Support::StaticTrace || anchors.len() < 2) =>
        {
            Err("HIGH_RISK_WITHOUT_TRACE: HIGH or CRITICAL needs a STATIC_TRACE of at least two anchors".into())
        }
        _ => Ok(()),
    }
}

/// Applies verdicts to `candidates` (shown as `cand-N` in order), appending each verdict to
/// the candidate's history. A candidate without a verdict stays UNRESOLVED; a rejected nit is
/// dropped, not escalated.
/// Adds `more` to a candidate's limitations, each once: a second verification round repeats
/// what the first already said.
fn note(limitations: &mut Vec<String>, more: impl IntoIterator<Item = String>) {
    let all = mem::take(limitations).into_iter().chain(more).collect();
    *limitations = super::texts(all);
}

/// Validation context bundled for [`validate_with_prior`].
pub struct VerifyInputs<'a> {
    pub context: &'a Context,
    pub reader: &'a dyn SnapshotReader,
    pub known: KnownDiagnostics<'a>,
    pub obligations: ObligationRules<'a>,
    pub scope: &'a str,
    pub prior_suggestions: &'a [(String, &'a PriorFindingSummary)],
}

pub fn validate(
    output: &VerifyOutput,
    candidates: Vec<Candidate>,
    context: &Context,
    reader: &dyn SnapshotReader,
    known: KnownDiagnostics<'_>,
    obligations: ObligationRules<'_>,
    scope: &str,
) -> Verified {
    validate_with_prior(
        output,
        candidates,
        &VerifyInputs {
            context,
            reader,
            known,
            obligations,
            scope,
            prior_suggestions: &[],
        },
    )
}

fn build_prior_refs<'a>(
    prior_suggestions: &'a [(String, &'a PriorFindingSummary)],
) -> Vec<PriorSuggestionRef<'a>> {
    prior_suggestions
        .iter()
        .map(|(id, p)| PriorSuggestionRef {
            suggestion_id: id.as_str(),
            finding_id: p.finding_id,
            run_id: p.run_id,
            review_revision: p.review_revision,
            fingerprint: p.fingerprint.as_ref(),
            title: &p.title,
            suggested_action: &p.suggested_action,
            comment_id: p.comment_id.as_deref(),
            comment_url: p.comment_url.as_deref(),
        })
        .collect()
}

struct EvaluatedCandidate {
    status: VerificationStatus,
    resolved_link: Option<crate::RevisionLink>,
    link_note: Option<String>,
}

fn evaluate_confirmation(
    candidate: &Candidate,
    verdict: &CandidateVerdict,
    anchors: &[CodeRef],
    evidence_ids: &[EvidenceId],
    inputs: &VerifyInputs<'_>,
    prior_refs: &[PriorSuggestionRef<'_>],
    problems: &mut Vec<String>,
) -> EvaluatedCandidate {
    let mut resolved_link = None;
    let mut link_note = None;
    let status = match verdict.verdict {
        Verdict::Rejected => VerificationStatus::Rejected,
        Verdict::Unresolved => VerificationStatus::Unresolved,
        // A reference that does not resolve breaks the answer's contract; dropping it
        // and confirming the rest would rewrite the model's proof.
        Verdict::Confirmed if !problems.is_empty() => VerificationStatus::Unresolved,
        Verdict::Confirmed => {
            match admissible(candidate, verdict, anchors, evidence_ids, inputs.context) {
                Err(problem) => {
                    problems.push(problem);
                    VerificationStatus::Unresolved
                }
                Ok(())
                    if anchors
                        .iter()
                        .any(|a| inputs.known.iter().any(|k| overlaps(a, k))) =>
                {
                    problems.push(
                        "DUPLICATES_EXISTING_DIAGNOSTIC: an imported diagnostic already covers \
                         this location; no comparable baseline shows it is new"
                            .into(),
                    );
                    VerificationStatus::Unresolved
                }
                Ok(()) => match &verdict.prior_advice {
                    Some(claim) => match validate_revision_link(
                        claim,
                        verdict.category,
                        verdict.support,
                        anchors,
                        prior_refs,
                    ) {
                        Ok(link) => {
                            resolved_link = link;
                            VerificationStatus::Confirmed
                        }
                        Err(RevisionLinkRejection::DropLink(why)) => {
                            link_note = Some(format!("{UNLINKED_PRIOR_PREFIX} {why}"));
                            VerificationStatus::Confirmed
                        }
                        Err(RevisionLinkRejection::RejectReversal(why)) => {
                            problems.push(why);
                            VerificationStatus::Unresolved
                        }
                    },
                    None => VerificationStatus::Confirmed,
                },
            }
        }
    };
    EvaluatedCandidate {
        status,
        resolved_link,
        link_note,
    }
}

/// Applies verdicts with deterministic validation of [`CandidateVerdict::prior_advice`] against
/// the exact prior suggestions handed to the verifier for this PR.
pub fn validate_with_prior(
    output: &VerifyOutput,
    mut candidates: Vec<Candidate>,
    inputs: &VerifyInputs<'_>,
) -> Verified {
    let prior_refs = build_prior_refs(inputs.prior_suggestions);
    let mut findings: Vec<Finding> = Vec::new();
    let mut confirmed_index: BTreeMap<String, usize> = BTreeMap::new();
    for (i, candidate) in candidates.iter_mut().enumerate() {
        let id = format!("cand-{}", i + 1);
        let mut found = output.verdicts.iter().filter(|v| v.candidate_id == id);
        let round = u32::try_from(candidate.verdicts.len() + 1).unwrap_or(u32::MAX);
        let (Some(verdict), None) = (found.next(), found.next()) else {
            let problem = format!("verifier gave no single verdict for {id}");
            candidate.verification_status = VerificationStatus::Unresolved;
            note(&mut candidate.limitations, [problem.clone()]);
            // Recorded too, so a later round keeps its number.
            candidate.verdicts.push(VerdictRecord {
                round,
                proposed: VerificationStatus::Pending,
                status: VerificationStatus::Unresolved,
                explanation: String::new(),
                alternatives_checked: Vec::new(),
                anchors: Vec::new(),
                evidence_ids: Vec::new(),
                engine_problems: vec![problem],
                attempt_id: None,
            });
            continue;
        };
        let mut problems = Vec::new();
        let anchors = inputs
            .context
            .anchors(&verdict.anchors, inputs.reader, &mut problems);
        let evidence_ids = inputs
            .context
            .evidence_ids(&verdict.evidence_ids, &mut problems);
        note(
            &mut candidate.limitations,
            verdict.limitations.iter().cloned(),
        );
        let eval = evaluate_confirmation(
            candidate,
            verdict,
            &anchors,
            &evidence_ids,
            inputs,
            &prior_refs,
            &mut problems,
        );
        candidate.verification_status = eval.status;
        note(
            &mut candidate.limitations,
            problems.iter().map(|p| format!("engine: {p}")),
        );
        candidate.verdicts.push(VerdictRecord {
            round,
            proposed: verdict.verdict.into(),
            status: candidate.verification_status,
            explanation: verdict.explanation.clone(),
            alternatives_checked: verdict.alternatives_checked.clone(),
            anchors: anchors.clone(),
            evidence_ids: evidence_ids.clone(),
            engine_problems: problems,
            attempt_id: None,
        });
        if candidate.verification_status != VerificationStatus::Confirmed {
            continue;
        }

        let mut finding = finding(
            candidate,
            verdict,
            anchors,
            evidence_ids,
            inputs.obligations,
            inputs.scope,
        );
        finding.revision_link = eval.resolved_link;
        if let Some(note_text) = eval.link_note {
            finding.limitations.push(note_text);
        }

        finding.suggested_change = change(
            verdict,
            inputs.context,
            inputs.reader,
            &mut finding.limitations,
        );
        let duplicate_target = verdict
            .same_defect_as
            .as_deref()
            .map(str::trim)
            .filter(|target| !target.is_empty() && *target != id)
            .and_then(|target| confirmed_index.get(target).copied());
        if let Some(target_idx) = duplicate_target {
            absorb_duplicate(&mut findings[target_idx], finding);
            confirmed_index.insert(id, target_idx);
            continue;
        }

        // Same-location findings are resolved once, most severe first, by `merge_overlapping`.
        confirmed_index.insert(id, findings.len());
        findings.push(finding);
    }
    Verified {
        candidates,
        findings,
    }
}

#[cfg(test)]
mod tests;
