//! Confirmed [`Finding`] and [`SuggestedChange`] construction from validated verdicts.

use super::super::context::Context;
use super::super::texts;
use super::{CandidateVerdict, ObligationRules};
use crate::invariants::InvariantVerificationKind;
use crate::{
    Candidate, CodeRef, EvidenceId, Finding, FindingId, Lifecycle, SnapshotReader, SourceSide,
    SuggestedChange, Support, derived_uuid, sha256,
};

/// The verdict's change when it names lines of a shown HEAD span; otherwise none, with the
/// reason among the finding's limitations. The finding stands either way.
pub(super) fn change(
    verdict: &CandidateVerdict,
    context: &Context,
    reader: &dyn SnapshotReader,
    limitations: &mut Vec<String>,
) -> Option<SuggestedChange> {
    let proposed = verdict.suggested_change.as_ref()?;
    let problem = match context.anchor(&proposed.anchor, reader) {
        Ok(code) if code.side == SourceSide::Head => {
            return Some(SuggestedChange {
                code,
                replacement: proposed.replacement.trim_end_matches('\n').to_owned(),
            });
        }
        Ok(_) => "it names BASE lines, not HEAD".to_owned(),
        Err(problem) => problem,
    };
    limitations.push(format!("engine: suggested change dropped: {problem}"));
    None
}

pub(super) fn finding(
    candidate: &Candidate,
    verdict: &CandidateVerdict,
    anchors: Vec<CodeRef>,
    evidence_ids: Vec<EvidenceId>,
    obligations: ObligationRules<'_>,
    scope: &str,
) -> Finding {
    let first = &anchors[0];
    // The claim kind and the anchored code itself, not its line number or wording: the same
    // problem keeps its fingerprint when lines above it move.
    let key = format!(
        "{:?}\0{}\0{}\0{}",
        verdict.category,
        first.path,
        first.end_line - first.start_line,
        first.content_sha256
    );
    let fingerprint = sha256(key.as_bytes());
    let rule_id = candidate
        .obligation_ids
        .iter()
        .find_map(|id| {
            obligations
                .iter()
                .find(|(oid, _)| oid == id)
                .map(|(_, rule)| (*rule).to_owned())
        })
        .or_else(|| candidate.preference_ids.first().cloned());
    Finding {
        id: FindingId(derived_uuid(&["finding", &fingerprint.to_string()])),
        category: verdict.category,
        severity: verdict.severity,
        support: verdict.support,
        title: verdict.title.clone(),
        explanation: verdict.explanation.clone(),
        triggering_conditions: candidate.conditions.clone(),
        consequence: candidate.consequences.join("; "),
        anchors,
        evidence_ids: evidence_ids
            .into_iter()
            .chain(candidate.evidence_ids.iter().copied())
            .fold(Vec::new(), |mut all, id| {
                if !all.contains(&id) {
                    all.push(id);
                }

                all
            }),
        rule_id,
        obligation_ids: candidate.obligation_ids.clone(),
        suggested_action: verdict.suggested_action.clone(),
        validation_expectation: verdict.validation_expectation.clone(),
        fingerprint,
        predecessor_finding_id: None,
        lifecycle: Lifecycle::Open,
        scope: scope.to_owned(),
        limitations: {
            let mut l = vec![
                "CONFIRMED by the verification policy on the shown spans; not a proof of the \
                 whole program"
                    .to_owned(),
            ];
            l.extend(texts(verdict.limitations.clone()));
            l
        },
        suggested_change: None,
        also: Vec::new(),
        proposed_by: candidate.provenance.clone().into_iter().collect(),
        invariant: candidate.invariant.as_ref().map(|inv| {
            let mut link = inv.clone();
            link.verification_kind = if verdict.support == Support::ExecutedCounterexample {
                InvariantVerificationKind::ExecutedRegression
            } else {
                InvariantVerificationKind::StaticRegression
            };
            link
        }),
        kept_check: None,
        revision_link: None,
    }
}
