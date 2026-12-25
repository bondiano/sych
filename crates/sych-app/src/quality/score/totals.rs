//! Per-run and suite-level quality totals, latency percentiles, and stage summaries.

use serde::Serialize;
use sych_core::eval_quality::{DefectAttribution, EvalStage, StageSummary};
use sych_core::{Coverage, FindingCategory, Recommendation};

use super::super::CaseDisposition;
use super::super::stages::Losses;

#[derive(Serialize)]
pub(in crate::quality) struct FindingBrief {
    pub(in crate::quality) category: FindingCategory,
    pub(in crate::quality) title: String,
    pub(in crate::quality) at: Vec<String>,
    pub(in crate::quality) labelled: bool,
    /// Indexes into `Measured::labels` this finding overlaps: candidates for `eval judge`.
    /// Nitpick labels are not indexed, though they make `labelled` true: by meaning a
    /// correctness finding on a nit is an overrated nit, never a matched defect.
    pub(in crate::quality) labels: Vec<usize>,
}

#[derive(Serialize)]
pub(in crate::quality) struct ObligationCheck {
    pub(in crate::quality) rule_id: String,
    pub(in crate::quality) expected: String,
    pub(in crate::quality) actual: String,
}

#[derive(Serialize, Default)]
pub(in crate::quality) struct Totals {
    pub(in crate::quality) runs: u32,
    pub(in crate::quality) errors: u32,
    pub(in crate::quality) expected_findings: u32,
    pub(in crate::quality) matched_expected: u32,
    /// Defect and rule-violation findings; nits and improvements are counted apart.
    pub(in crate::quality) correctness_findings: u32,
    pub(in crate::quality) labelled_findings: u32,
    pub(in crate::quality) clean_runs: u32,
    pub(in crate::quality) clean_runs_with_correctness_finding: u32,
    /// Safe runs with a correctness finding that is neither tolerated nor a labelled nit.
    pub(in crate::quality) clean_runs_with_false_finding: u32,
    /// Correctness findings on a tolerated location and on a labelled nit.
    pub(in crate::quality) tolerated_findings: u32,
    pub(in crate::quality) overrated_nits: u32,
    pub(in crate::quality) unknown_runs: u32,
    pub(in crate::quality) unknown_kept: u32,
    pub(in crate::quality) obligation_checks: u32,
    pub(in crate::quality) obligation_agreements: u32,
    pub(in crate::quality) nits: u32,
    pub(in crate::quality) expected_nits: u32,
    pub(in crate::quality) matched_nits: u32,
    pub(in crate::quality) model_attempts: u32,
    pub(in crate::quality) discovery_attempts: u32,
    pub(in crate::quality) verifier_attempts: u32,
    pub(in crate::quality) provider_errors: u32,
    pub(in crate::quality) duplicate_collapsed: u32,
    pub(in crate::quality) distinct_defects_preserved: u32,
    pub(in crate::quality) cost_known_micro_usd: u64,
    pub(in crate::quality) unknown_cost_attempts: u32,
    pub(in crate::quality) total_duration_ms: u64,
    #[serde(skip)]
    latencies_ms: Vec<u64>,
    pub(in crate::quality) latency_ms_mean: Option<u64>,
    pub(in crate::quality) latency_ms_p50: Option<u64>,
    pub(in crate::quality) latency_ms_p95: Option<u64>,
    /// Labelled defects only a rejected or unresolved candidate reached: verifier misses.
    pub(in crate::quality) verifier_dropped: u32,
    #[serde(flatten)]
    pub(in crate::quality) losses: Losses,
    /// Obligations left UNKNOWN because their required context did not fit.
    pub(in crate::quality) context_limited: u32,
    /// Runs short of `COMPLETE_FOR_SCOPE`, and paths the reviews left unreviewed.
    pub(in crate::quality) partial_coverage_runs: u32,
    pub(in crate::quality) unreviewed_paths: u32,
    /// Labelled nitpicks a nit or improvement finding hit.
    pub(in crate::quality) nit_recall: Option<f64>,
    /// Labelled of all correctness findings.
    pub(in crate::quality) precision: Option<f64>,
    /// Matched of all expected findings.
    pub(in crate::quality) recall: Option<f64>,
    pub(in crate::quality) clean_false_positive_rate: Option<f64>,
    pub(in crate::quality) clean_false_finding_rate: Option<f64>,
    pub(in crate::quality) unknown_kept_rate: Option<f64>,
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
    pub(in crate::quality) fn finish(&mut self) {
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

    pub(in crate::quality) fn add(&mut self, r: &RunReport) {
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
        self.discovery_attempts += m.discovery_attempts;
        self.verifier_attempts += m.verifier_attempts;
        self.provider_errors += m.provider_errors;
        self.duplicate_collapsed += m.duplicate_collapsed;
        self.distinct_defects_preserved += m.distinct_defects_preserved;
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

    pub(in crate::quality) fn to_stage_summary(
        &self,
        stage: EvalStage,
        missing_measurements: u32,
    ) -> StageSummary {
        StageSummary {
            stage,
            runs: self.runs,
            errors: self.errors,
            provider_errors: self.provider_errors,
            missing_measurements,
            expected_findings: self.expected_findings,
            matched_expected: self.matched_expected,
            recall: self.recall,
            precision: self.precision,
            clean_runs: self.clean_runs,
            clean_false_positive_rate: self.clean_false_positive_rate,
            clean_false_finding_rate: self.clean_false_finding_rate,
            discovery_attempts: self.discovery_attempts,
            verifier_attempts: self.verifier_attempts,
            duplicate_collapsed: self.duplicate_collapsed,
            distinct_defects_preserved: self.distinct_defects_preserved,
            cost_known_micro_usd: self.cost_known_micro_usd,
            unknown_cost_attempts: self.unknown_cost_attempts,
            latency_ms_p50: self.latency_ms_p50,
            latency_ms_p95: self.latency_ms_p95,
        }
    }
}

#[derive(Serialize)]
pub(in crate::quality) struct Measured {
    pub(in crate::quality) run_id: String,
    pub(in crate::quality) recommendation: Recommendation,
    pub(in crate::quality) coverage: Coverage,
    pub(in crate::quality) expected_findings: u32,
    pub(in crate::quality) matched_expected: u32,
    pub(in crate::quality) correctness_findings: u32,
    pub(in crate::quality) labelled_findings: u32,
    pub(in crate::quality) tolerated_findings: u32,
    /// Correctness findings on a location labelled as a nitpick: right place, inflated category.
    pub(in crate::quality) overrated_nits: u32,
    pub(in crate::quality) nits: u32,
    /// Labelled nitpicks and the ones a nit or improvement finding hit.
    pub(in crate::quality) expected_nits: u32,
    pub(in crate::quality) matched_nits: u32,
    pub(in crate::quality) obligations: Vec<ObligationCheck>,
    /// `unknown` cases: no correctness finding and something left UNKNOWN or partial.
    pub(in crate::quality) unknown_kept: Option<bool>,
    /// Labelled defects and rule violations by meaning, in label order: what `eval judge` matches.
    pub(in crate::quality) labels: Vec<String>,
    /// `unknown` cases: what the review left open, to judge it against the labelled unknown.
    pub(in crate::quality) left_open: Vec<String>,
    pub(in crate::quality) findings: Vec<FindingBrief>,
    /// Stable IDs of expected defects matched by this run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::quality) matched_defect_ids: Vec<String>,
    /// Stable IDs and furthest pipeline stage of missed expected defects.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::quality) missed_defects: Vec<DefectAttribution>,
    pub(in crate::quality) model_attempts: u32,
    #[serde(default)]
    pub(in crate::quality) discovery_attempts: u32,
    #[serde(default)]
    pub(in crate::quality) verifier_attempts: u32,
    #[serde(default)]
    pub(in crate::quality) provider_errors: u32,
    #[serde(default)]
    pub(in crate::quality) duplicate_collapsed: u32,
    #[serde(default)]
    pub(in crate::quality) distinct_defects_preserved: u32,
    pub(in crate::quality) cost_known_micro_usd: u64,
    pub(in crate::quality) unknown_cost_attempts: u32,
    /// Wall-clock duration of this review run in milliseconds.
    pub(in crate::quality) duration_ms: u64,
    /// Labelled defects a rejected or unresolved candidate hit and no correctness finding did.
    pub(in crate::quality) verifier_dropped: u32,
    #[serde(flatten)]
    pub(in crate::quality) losses: Losses,
    pub(in crate::quality) context_limited: u32,
    pub(in crate::quality) unreviewed_paths: u32,
}

#[derive(Serialize)]
pub(in crate::quality) struct RunReport {
    pub(in crate::quality) id: String,
    pub(in crate::quality) language: String,
    pub(in crate::quality) variant: CaseDisposition,
    pub(in crate::quality) run: u32,
    pub(in crate::quality) error: Option<String>,
    pub(in crate::quality) measured: Option<Measured>,
}
