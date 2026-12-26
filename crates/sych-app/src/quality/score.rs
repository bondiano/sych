//! Scoring of one reviewed case against its labels, and the totals over runs.

mod totals;

pub(super) use totals::{FindingBrief, Measured, ObligationCheck, RunReport, Totals};

use sych_core::{
    Candidate, CodeRef, Coverage, FindingCategory, ObligationStatus, PreFilterDisposition,
    ReviewResult, VerificationStatus,
};

use super::stages::{Shown, attribute_losses, context_limited, missed};
use super::{CaseDisposition, ExpectedFinding, Location, QualityCase};
use crate::eval::status_tag;

pub(super) fn overlaps(r: &CodeRef, l: &Location) -> bool {
    r.side == l.side && r.path == l.path && r.start_line <= l.end_line && l.start_line <= r.end_line
}

fn touches(f: &Remark<'_>, spots: &[&Location]) -> bool {
    f.anchors
        .iter()
        .any(|a| spots.iter().any(|l| overlaps(a, l)))
}

/// A reported remark: a verified finding, or for baseline A an unverified candidate.
pub(super) struct Remark<'a> {
    pub(super) category: FindingCategory,
    title: &'a str,
    anchors: &'a [CodeRef],
    /// `CONFIRMED` for a finding; a candidate's own status otherwise.
    pub(super) status: VerificationStatus,
    /// Pre-filter disposition of a candidate, when panel voting ran.
    pub(super) pre_filter: Option<&'a PreFilterDisposition>,
}

pub(super) fn correctness(c: FindingCategory) -> bool {
    matches!(c, FindingCategory::Defect | FindingCategory::RuleViolation)
}

pub(super) fn remarks(result: &ReviewResult) -> Vec<Remark<'_>> {
    result
        .findings
        .iter()
        .map(|f| Remark {
            category: f.category,
            title: &f.title,
            anchors: &f.anchors,
            status: VerificationStatus::Confirmed,
            pre_filter: None,
        })
        .collect()
}

/// The findings kept inside the ones that absorbed them.
fn also_remarks(result: &ReviewResult) -> Vec<Remark<'_>> {
    result
        .findings
        .iter()
        .flat_map(|f| &f.also)
        .map(|a| Remark {
            category: a.category,
            title: &a.title,
            anchors: &a.anchors,
            status: VerificationStatus::Confirmed,
            pre_filter: None,
        })
        .collect()
}

pub(super) fn candidate_remarks<'a>(
    candidates: impl IntoIterator<Item = &'a Candidate>,
) -> Vec<Remark<'a>> {
    candidates
        .into_iter()
        .map(|c| Remark {
            category: c.category,
            title: &c.claim,
            anchors: &c.anchors,
            status: c.verification_status,
            pre_filter: c.pre_filter.as_ref(),
        })
        .collect()
}

/// Correctness findings on a labelled nit (overrated) and, of the rest, on a tolerated location.
fn not_false(
    case: &QualityCase,
    nits: &[&ExpectedFinding],
    findings: &[&Remark<'_>],
) -> (usize, usize) {
    let nit_spots: Vec<&Location> = nits.iter().flat_map(|e| &e.evidence_locations).collect();
    // shortcut: tolerance is by overlapping lines, so a wrong claim on a tolerated line is hidden; the owner reads the titles.
    let tolerated_spots: Vec<&Location> = case
        .expected
        .tolerated
        .iter()
        .flat_map(|t| &t.evidence_locations)
        .collect();
    let overrated = findings.iter().filter(|f| touches(f, &nit_spots)).count();
    let tolerated = findings
        .iter()
        .filter(|f| !touches(f, &nit_spots) && touches(f, &tolerated_spots))
        .count();
    (overrated, tolerated)
}

/// Labels some remark's anchor overlaps.
pub(super) fn hits(labels: &[&ExpectedFinding], found: &[&Remark<'_>]) -> usize {
    labels
        .iter()
        .filter(|e| {
            found.iter().any(|f| {
                f.anchors
                    .iter()
                    .any(|a| e.evidence_locations.iter().any(|l| overlaps(a, l)))
            })
        })
        .count()
}

/// Labelled defects in `missed` a rejected or unresolved correctness candidate hit.
fn verifier_dropped(missed: &[(usize, &ExpectedFinding)], candidates: &[Remark<'_>]) -> usize {
    let dropped: Vec<_> = candidates
        .iter()
        .filter(|c| correctness(c.category) && c.status != VerificationStatus::Confirmed)
        .collect();
    let labels: Vec<&ExpectedFinding> = missed.iter().map(|(_, e)| *e).collect();
    hits(&labels, &dropped)
}

/// UNKNOWN obligations, unresolved questions and unreviewed paths, as the review stated them.
fn open_questions(result: &ReviewResult) -> Vec<String> {
    let unknown = result.obligations.iter().filter_map(|o| match &o.status {
        ObligationStatus::Unknown {
            reason_code,
            next_evidence_needed,
        } => Some(format!(
            "{} UNKNOWN ({reason_code}): {} — needs {next_evidence_needed}",
            o.rule_id, o.question
        )),
        _ => None,
    });
    let gaps = result
        .excluded_or_unreviewed
        .iter()
        .map(|g| format!("{}: {}", g.path, g.reason));
    unknown
        .chain(result.unresolved_questions.iter().cloned())
        .chain(gaps)
        .collect()
}

/// The labelled obligations and the status the review gave each.
fn obligation_checks(case: &QualityCase, result: &ReviewResult) -> Vec<ObligationCheck> {
    case.expected
        .obligations
        .iter()
        .map(|o| ObligationCheck {
            rule_id: o.rule_id.clone(),
            expected: o.expected_status.to_uppercase(),
            actual: result
                .obligations
                .iter()
                .find(|r| r.rule_id == o.rule_id)
                .map_or("ABSENT", |r| status_tag(&r.status))
                .into(),
        })
        .collect()
}

fn build_finding_briefs(
    remarks: &[Remark<'_>],
    labels: &[&Location],
    expected: &[&ExpectedFinding],
) -> Vec<FindingBrief> {
    remarks
        .iter()
        .map(|f| FindingBrief {
            category: f.category,
            title: f.title.to_owned(),
            at: f
                .anchors
                .iter()
                .map(|a| format!("{}:{}-{}", a.path, a.start_line, a.end_line))
                .collect(),
            labelled: f
                .anchors
                .iter()
                .any(|a| labels.iter().any(|l| overlaps(a, l))),
            labels: (0..expected.len())
                .filter(|&i| hits(&[expected[i]], &[f]) > 0)
                .collect(),
        })
        .collect()
}

/// `candidates`: every candidate with its verification status; empty without a verifier.
pub(super) fn score(
    case: &QualityCase,
    result: &ReviewResult,
    remarks: &[Remark<'_>],
    candidates: &[Remark<'_>],
    shown: &Shown<'_>,
) -> Measured {
    let labels: Vec<&Location> = case
        .expected
        .findings
        .iter()
        .flat_map(|f| &f.evidence_locations)
        .collect();
    let (expected_nits, expected): (Vec<_>, Vec<_>) = case
        .expected
        .findings
        .iter()
        .partition(|f| f.category == "nitpick");
    let findings = build_finding_briefs(remarks, &labels, &expected);
    let correctness_findings: Vec<_> = remarks.iter().filter(|f| correctness(f.category)).collect();
    let nit_findings: Vec<_> = remarks
        .iter()
        .filter(|f| !correctness(f.category))
        .collect();
    // A finding merged into an overlapping one still reports its claim: it counts for recall,
    // not as another published finding.
    let merged = also_remarks(result);
    let reported: Vec<&Remark<'_>> = correctness_findings
        .iter()
        .copied()
        .chain(merged.iter().filter(|f| correctness(f.category)))
        .collect();
    let nits_reported: Vec<&Remark<'_>> = nit_findings
        .iter()
        .copied()
        .chain(merged.iter().filter(|f| !correctness(f.category)))
        .collect();
    let matched_defect_ids: Vec<String> = expected
        .iter()
        .enumerate()
        .filter(|(_, e)| hits(&[*e], &reported) > 0)
        .map(|(i, e)| e.defect_id(&case.id, i))
        .collect();
    let matched = matched_defect_ids.len();
    let missed_pairs = missed(&expected, &reported);
    let (losses, missed_defects) = attribute_losses(&case.id, &missed_pairs, candidates, shown);
    let (overrated_nits, tolerated) = not_false(case, &expected_nits, &correctness_findings);
    let obligations = obligation_checks(case, result);
    let left_open = result.coverage != Coverage::CompleteForScope
        || result
            .obligations
            .iter()
            .any(|o| status_tag(&o.status) == "UNKNOWN");
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let usage = &result.usage_summary;
    Measured {
        run_id: result.run_id.to_string(),
        recommendation: result.recommendation,
        coverage: result.coverage,
        expected_findings: count(expected.len()),
        matched_expected: count(matched),
        correctness_findings: count(correctness_findings.len()),
        labelled_findings: count(
            findings
                .iter()
                .filter(|f| correctness(f.category) && f.labelled)
                .count(),
        ),
        tolerated_findings: count(tolerated),
        overrated_nits: count(overrated_nits),
        nits: count(nit_findings.len()),
        expected_nits: count(expected_nits.len()),
        matched_nits: count(hits(&expected_nits, &nits_reported)),
        obligations,
        unknown_kept: (case.variant == CaseDisposition::Unknown)
            .then_some(correctness_findings.is_empty() && left_open),
        labels: expected
            .iter()
            .map(|e| format!("{} — {}", e.semantic_target, e.required_condition))
            .collect(),
        left_open: if case.variant == CaseDisposition::Unknown {
            open_questions(result)
        } else {
            Vec::new()
        },
        findings,
        matched_defect_ids,
        missed_defects,
        model_attempts: usage.model_attempts,
        discovery_attempts: 0,
        verifier_attempts: 0,
        provider_errors: 0,
        duplicate_collapsed: 0,
        distinct_defects_preserved: count(matched),
        cost_known_micro_usd: usage.cost.known.0,
        unknown_cost_attempts: usage.cost.unknown_cost_attempts,
        duration_ms: 0,
        verifier_dropped: count(verifier_dropped(&missed_pairs, candidates)),
        losses,
        context_limited: count(context_limited(result)),
        unreviewed_paths: count(result.excluded_or_unreviewed.len()),
    }
}

#[cfg(test)]
mod tests;
