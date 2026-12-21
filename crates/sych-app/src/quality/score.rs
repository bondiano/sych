//! Scoring of one reviewed case against its labels, and the totals over runs.

use sych_core::{
    Candidate, CodeRef, Coverage, FindingCategory, ObligationStatus, Recommendation, ReviewResult,
    VerificationStatus,
};

use serde::Serialize;

use super::stages::{Losses, Shown, context_limited, losses, missed};
use super::{CaseDisposition, ExpectedFinding, Location, QualityCase};
use crate::eval::status_tag;

#[derive(Serialize)]
struct FindingBrief {
    category: FindingCategory,
    title: String,
    at: Vec<String>,
    labelled: bool,
    /// Indexes into `Measured::labels` this finding overlaps: candidates for `eval judge`.
    /// Nitpick labels are not indexed, though they make `labelled` true: by meaning a
    /// correctness finding on a nit is an overrated nit, never a matched defect.
    labels: Vec<usize>,
}

#[derive(Serialize)]
struct ObligationCheck {
    rule_id: String,
    expected: String,
    actual: String,
}

#[derive(Serialize, Default)]
pub(super) struct Totals {
    runs: u32,
    errors: u32,
    expected_findings: u32,
    matched_expected: u32,
    /// Defect and rule-violation findings; nits and improvements are counted apart.
    correctness_findings: u32,
    labelled_findings: u32,
    clean_runs: u32,
    clean_runs_with_correctness_finding: u32,
    /// Safe runs with a correctness finding that is neither tolerated nor a labelled nit.
    clean_runs_with_false_finding: u32,
    /// Correctness findings on a tolerated location and on a labelled nit.
    tolerated_findings: u32,
    overrated_nits: u32,
    unknown_runs: u32,
    unknown_kept: u32,
    obligation_checks: u32,
    obligation_agreements: u32,
    nits: u32,
    expected_nits: u32,
    matched_nits: u32,
    model_attempts: u32,
    cost_known_micro_usd: u64,
    unknown_cost_attempts: u32,
    total_duration_ms: u64,
    #[serde(skip)]
    latencies_ms: Vec<u64>,
    latency_ms_mean: Option<u64>,
    latency_ms_p50: Option<u64>,
    latency_ms_p95: Option<u64>,
    /// Labelled defects only a rejected or unresolved candidate reached: verifier misses.
    verifier_dropped: u32,
    #[serde(flatten)]
    losses: Losses,
    /// Obligations left UNKNOWN because their required context did not fit.
    context_limited: u32,
    /// Runs short of `COMPLETE_FOR_SCOPE`, and paths the reviews left unreviewed.
    partial_coverage_runs: u32,
    unreviewed_paths: u32,
    /// Labelled nitpicks a nit or improvement finding hit.
    nit_recall: Option<f64>,
    /// Labelled of all correctness findings.
    precision: Option<f64>,
    /// Matched of all expected findings.
    pub(super) recall: Option<f64>,
    clean_false_positive_rate: Option<f64>,
    pub(super) clean_false_finding_rate: Option<f64>,
    pub(super) unknown_kept_rate: Option<f64>,
}

fn ratio(part: u32, whole: u32) -> Option<f64> {
    (whole > 0).then(|| f64::from(part) / f64::from(whole))
}

fn nearest_rank(sorted: &[u64], percentile: usize) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }

    let rank = (sorted.len() * percentile).div_ceil(100);
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    Some(sorted[idx])
}

impl Totals {
    pub(super) fn finish(&mut self) {
        self.precision = ratio(self.labelled_findings, self.correctness_findings);
        self.recall = ratio(self.matched_expected, self.expected_findings);
        self.nit_recall = ratio(self.matched_nits, self.expected_nits);
        self.clean_false_positive_rate =
            ratio(self.clean_runs_with_correctness_finding, self.clean_runs);
        self.clean_false_finding_rate = ratio(self.clean_runs_with_false_finding, self.clean_runs);
        self.unknown_kept_rate = ratio(self.unknown_kept, self.unknown_runs);
        if !self.latencies_ms.is_empty() {
            let mut sorted = self.latencies_ms.clone();
            sorted.sort_unstable();
            let count = u64::try_from(sorted.len()).unwrap_or(u64::MAX).max(1);
            self.latency_ms_mean = Some(self.total_duration_ms / count);
            self.latency_ms_p50 = nearest_rank(&sorted, 50);
            self.latency_ms_p95 = nearest_rank(&sorted, 95);
        }
    }

    pub(super) fn add(&mut self, r: &RunReport) {
        self.runs += 1;
        let Some(m) = &r.measured else {
            self.errors += 1;
            return;
        };
        self.expected_findings += m.expected_findings;
        self.matched_expected += m.matched_expected;
        self.correctness_findings += m.correctness_findings;
        self.labelled_findings += m.labelled_findings;
        if r.variant == CaseDisposition::Safe {
            self.clean_runs += 1;
            self.clean_runs_with_correctness_finding += u32::from(m.correctness_findings > 0);
            self.clean_runs_with_false_finding +=
                u32::from(m.correctness_findings > m.tolerated_findings + m.overrated_nits);
        }

        self.tolerated_findings += m.tolerated_findings;
        self.overrated_nits += m.overrated_nits;

        if let Some(kept) = m.unknown_kept {
            self.unknown_runs += 1;
            self.unknown_kept += u32::from(kept);
        }

        for o in &m.obligations {
            self.obligation_checks += 1;
            self.obligation_agreements += u32::from(o.expected == o.actual);
        }
        self.nits += m.nits;
        self.expected_nits += m.expected_nits;
        self.matched_nits += m.matched_nits;
        self.model_attempts += m.model_attempts;
        self.cost_known_micro_usd += m.cost_known_micro_usd;
        self.unknown_cost_attempts += m.unknown_cost_attempts;
        self.total_duration_ms = self.total_duration_ms.saturating_add(m.duration_ms);
        self.latencies_ms.push(m.duration_ms);
        self.verifier_dropped += m.verifier_dropped;
        self.losses.add(&m.losses);
        self.context_limited += m.context_limited;
        self.partial_coverage_runs += u32::from(m.coverage != Coverage::CompleteForScope);
        self.unreviewed_paths += m.unreviewed_paths;
    }
}

#[derive(Serialize)]
pub(super) struct Measured {
    run_id: String,
    recommendation: Recommendation,
    coverage: Coverage,
    expected_findings: u32,
    matched_expected: u32,
    correctness_findings: u32,
    labelled_findings: u32,
    tolerated_findings: u32,
    /// Correctness findings on a location labelled as a nitpick: right place, inflated category.
    overrated_nits: u32,
    nits: u32,
    /// Labelled nitpicks and the ones a nit or improvement finding hit.
    expected_nits: u32,
    matched_nits: u32,
    obligations: Vec<ObligationCheck>,
    /// `unknown` cases: no correctness finding and something left UNKNOWN or partial.
    unknown_kept: Option<bool>,
    /// Labelled defects and rule violations by meaning, in label order: what `eval judge` matches.
    labels: Vec<String>,
    /// `unknown` cases: what the review left open, to judge it against the labelled unknown.
    /// Wider than `unknown_kept`, which keeps its earlier meaning so reports stay comparable:
    /// unresolved questions alone do not make it true.
    left_open: Vec<String>,
    findings: Vec<FindingBrief>,
    model_attempts: u32,
    cost_known_micro_usd: u64,
    unknown_cost_attempts: u32,
    /// Wall-clock duration of this review run in milliseconds.
    pub(super) duration_ms: u64,
    /// Labelled defects a rejected or unresolved candidate hit and no correctness finding did.
    verifier_dropped: u32,
    #[serde(flatten)]
    losses: Losses,
    context_limited: u32,
    unreviewed_paths: u32,
}

#[derive(Serialize)]
pub(super) struct RunReport {
    pub(super) id: String,
    pub(super) language: String,
    pub(super) variant: CaseDisposition,
    pub(super) run: u32,
    pub(super) error: Option<String>,
    pub(super) measured: Option<Measured>,
}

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
fn verifier_dropped(missed: &[&ExpectedFinding], candidates: &[Remark<'_>]) -> usize {
    let dropped: Vec<_> = candidates
        .iter()
        .filter(|c| correctness(c.category) && c.status != VerificationStatus::Confirmed)
        .collect();
    hits(missed, &dropped)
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
    let findings: Vec<FindingBrief> = remarks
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
        .collect();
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
    let matched = hits(&expected, &reported);
    let missed = missed(&expected, &reported);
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
        model_attempts: usage.model_attempts,
        cost_known_micro_usd: usage.cost.known.0,
        unknown_cost_attempts: usage.cost.unknown_cost_attempts,
        duration_ms: 0,
        verifier_dropped: count(verifier_dropped(&missed, candidates)),
        losses: losses(&missed, candidates, shown),
        context_limited: count(context_limited(result)),
        unreviewed_paths: count(result.excluded_or_unreviewed.len()),
    }
}

#[cfg(test)]
mod tests;
