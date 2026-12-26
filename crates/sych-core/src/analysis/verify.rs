//! Candidate verification: every candidate ends CONFIRMED, REJECTED or
//! UNRESOLVED, and only a confirmed one with an admissible basis becomes a finding.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::mem;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::aggregation::merge_provenance;
use super::context::{Anchor, Context};
use super::discovery::ContextAsk;
use crate::invariants::InvariantVerificationKind;
use crate::{
    AlsoFinding, Candidate, CodeRef, EvidenceId, Finding, FindingCategory, FindingId, Lifecycle,
    ObligationId, Severity, SnapshotReader, SourceSide, SuggestedChange, Support, VerdictRecord,
    VerificationStatus, derived_uuid, sha256,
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

pub fn validate(
    output: &VerifyOutput,
    mut candidates: Vec<Candidate>,
    context: &Context,
    reader: &dyn SnapshotReader,
    known: KnownDiagnostics<'_>,
    obligations: ObligationRules<'_>,
    scope: &str,
) -> Verified {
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
        let anchors = context.anchors(&verdict.anchors, reader, &mut problems);
        let evidence_ids = context.evidence_ids(&verdict.evidence_ids, &mut problems);
        note(
            &mut candidate.limitations,
            verdict.limitations.iter().cloned(),
        );
        candidate.verification_status = match verdict.verdict {
            Verdict::Rejected => VerificationStatus::Rejected,
            Verdict::Unresolved => VerificationStatus::Unresolved,
            // A reference that does not resolve breaks the answer's contract; dropping it
            // and confirming the rest would rewrite the model's proof.
            Verdict::Confirmed if !problems.is_empty() => VerificationStatus::Unresolved,
            Verdict::Confirmed => {
                match admissible(candidate, verdict, &anchors, &evidence_ids, context) {
                    Err(problem) => {
                        problems.push(problem);
                        VerificationStatus::Unresolved
                    }
                    Ok(()) if anchors.iter().any(|a| known.iter().any(|k| overlaps(a, k))) => {
                        problems.push(
                            "DUPLICATES_EXISTING_DIAGNOSTIC: an imported diagnostic already covers \
                             this location; no comparable baseline shows it is new"
                                .into(),
                        );
                        VerificationStatus::Unresolved
                    }
                    Ok(()) => VerificationStatus::Confirmed,
                }
            }
        };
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
            obligations,
            scope,
        );
        finding.suggested_change = change(verdict, context, reader, &mut finding.limitations);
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

/// Merges a confirmed duplicate candidate's provenance, rules, and evidence into `primary`
/// without repeating identical prose inside `Finding.also`.
fn absorb_duplicate(primary: &mut Finding, duplicate: Finding) {
    merge_provenance(&mut primary.proposed_by, &duplicate.proposed_by);
    let correctness = |c| matches!(c, FindingCategory::Defect | FindingCategory::RuleViolation);
    if primary.rule_id.is_none()
        && (correctness(duplicate.category) || !correctness(primary.category))
    {
        primary.rule_id = duplicate.rule_id;
    }

    for oid in duplicate.obligation_ids {
        if !primary.obligation_ids.contains(&oid) {
            primary.obligation_ids.push(oid);
        }
    }

    for eid in duplicate.evidence_ids {
        if !primary.evidence_ids.contains(&eid) {
            primary.evidence_ids.push(eid);
        }
    }

    if duplicate.severity > primary.severity {
        primary.severity = duplicate.severity;
    }

    if primary.suggested_change.is_none() {
        primary.suggested_change = duplicate.suggested_change;
    }

    if let Some(dup_inv) = duplicate.invariant {
        match &mut primary.invariant {
            None => primary.invariant = Some(dup_inv),
            Some(prim_inv)
                if dup_inv.verification_kind == InvariantVerificationKind::ExecutedRegression
                    && prim_inv.verification_kind
                        != InvariantVerificationKind::ExecutedRegression =>
            {
                *prim_inv = dup_inv;
            }
            Some(_) => {}
        }
    }
}

/// One finding per location: confirmed findings whose anchors overlap are reported once, by
/// the most severe. Overlapping lines do not make two claims one, so each absorbed finding's
/// claim, conditions, consequence and anchors are kept in its `also`, and its rule and evidence
/// ids join the kept finding.
pub fn merge_overlapping(mut findings: Vec<Finding>) -> Vec<Finding> {
    findings.sort_by_key(|f| Reverse(f.severity));
    let mut kept: Vec<Finding> = Vec::new();
    for f in findings {
        let same = kept.iter_mut().find(|k| {
            k.anchors
                .iter()
                .any(|a| f.anchors.iter().any(|b| overlaps(a, b)))
        });
        match same {
            Some(k) => {
                k.also.push(AlsoFinding {
                    category: f.category,
                    severity: f.severity,
                    title: f.title,
                    explanation: f.explanation,
                    triggering_conditions: f.triggering_conditions,
                    consequence: f.consequence,
                    anchors: f.anchors,
                });
                k.also.extend(f.also);
                // A waiver of the kept finding must not hide an absorbed one's rule.
                let correctness =
                    |c| matches!(c, FindingCategory::Defect | FindingCategory::RuleViolation);
                if k.rule_id.is_none() && (correctness(f.category) || !correctness(k.category)) {
                    k.rule_id = f.rule_id;
                }

                for id in f.obligation_ids {
                    if !k.obligation_ids.contains(&id) {
                        k.obligation_ids.push(id);
                    }
                }

                for id in f.evidence_ids {
                    if !k.evidence_ids.contains(&id) {
                        k.evidence_ids.push(id);
                    }
                }
            }
            None => kept.push(f),
        }
    }
    kept
}

/// The verdict's change when it names lines of a shown HEAD span; otherwise none, with the
/// reason among the finding's limitations. The finding stands either way.
fn change(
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

fn finding(
    candidate: &Candidate,
    verdict: &CandidateVerdict,
    anchors: Vec<CodeRef>,
    evidence_ids: Vec<crate::EvidenceId>,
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
            l.extend(super::texts(verdict.limitations.clone()));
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
    }
}
