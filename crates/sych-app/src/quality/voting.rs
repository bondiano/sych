//! Offline voting-threshold sweep over frozen pre-filter discovery candidates.
//!
//! Pure voting (`k`-of-`N` without `Verifier`) is strictly benchmark-only: it scores every
//! threshold `k = 1..=panel_size` over the exact same frozen candidate pools that the verifier
//! judged, reporting precision, recall, clean false-finding rate, and true findings lost at each
//! voting threshold.

use serde::Serialize;
use sych_core::analysis::{Discovered, cluster_candidates};
use sych_core::{Candidate, CodeRef, FindingCategory, ReviewResult};

use super::score::{correctness, overlaps};
use super::{CaseDisposition, ExpectedFinding, Location, QualityCase};

#[derive(Debug, Clone, Serialize)]
pub(super) struct ThresholdMetrics {
    pub(super) threshold: u32,
    pub(super) panel_size: u32,
    pub(super) expected_findings: u32,
    pub(super) matched_expected: u32,
    pub(super) correctness_findings: u32,
    pub(super) labelled_findings: u32,
    pub(super) clean_runs: u32,
    pub(super) clean_runs_with_false_finding: u32,
    pub(super) precision: Option<f64>,
    pub(super) recall: Option<f64>,
    pub(super) clean_false_finding_rate: Option<f64>,
    /// Ground-truth defects discovered by at least one reviewer (`k = 1`) that threshold `k`
    /// dropped.
    pub(super) true_findings_lost_from_pool: u32,
    /// Ground-truth defects confirmed by the evidence-based verifier on the same runs that
    /// threshold `k` dropped (e.g. valid singleton findings).
    pub(super) true_findings_lost_vs_verifier: u32,
}

#[derive(Default)]
struct Accumulator {
    expected_findings: u32,
    matched_expected: u32,
    correctness_findings: u32,
    labelled_findings: u32,
    clean_runs: u32,
    clean_runs_with_false_finding: u32,
    true_findings_lost_from_pool: u32,
    true_findings_lost_vs_verifier: u32,
}

pub(super) struct VotingSweep {
    panel_size: u32,
    buckets: Vec<Accumulator>,
}

fn ratio(part: u32, whole: u32) -> Option<f64> {
    (whole > 0).then(|| f64::from(part) / f64::from(whole))
}

fn anchors_touch(anchors: &[CodeRef], spots: &[&Location]) -> bool {
    anchors.iter().any(|a| spots.iter().any(|l| overlaps(a, l)))
}

fn label_hit_by_clusters(label: &ExpectedFinding, cluster_anchors: &[Vec<CodeRef>]) -> bool {
    cluster_anchors.iter().any(|anchors| {
        anchors
            .iter()
            .any(|a| label.evidence_locations.iter().any(|l| overlaps(a, l)))
    })
}

fn label_hit_by_result(label: &ExpectedFinding, result: &ReviewResult) -> bool {
    result.findings.iter().any(|f| {
        let primary = correctness(f.category)
            && f.anchors
                .iter()
                .any(|a| label.evidence_locations.iter().any(|l| overlaps(a, l)));
        let also = f.also.iter().any(|a| {
            correctness(a.category)
                && a.anchors
                    .iter()
                    .any(|r| label.evidence_locations.iter().any(|l| overlaps(r, l)))
        });
        primary || also
    })
}

fn correctness_clusters(discovered: &[Discovered]) -> Vec<(u32, Vec<CodeRef>)> {
    let mut raw: Vec<Candidate> = discovered
        .iter()
        .filter(|d| d.audit.is_none())
        .flat_map(|d| d.candidates.iter().cloned())
        .collect();
    cluster_candidates(&mut raw)
        .into_iter()
        .filter_map(|cluster| {
            let is_correctness = cluster.candidate_indices.iter().any(|&i| {
                matches!(
                    raw[i].category,
                    FindingCategory::Defect | FindingCategory::RuleViolation
                )
            });
            if !is_correctness {
                return None;
            }

            let anchors: Vec<CodeRef> = cluster
                .candidate_indices
                .into_iter()
                .flat_map(|i| raw[i].anchors.iter().cloned())
                .collect();
            Some((cluster.votes, anchors))
        })
        .collect()
}

impl VotingSweep {
    pub(super) fn new() -> Self {
        Self {
            panel_size: 1,
            buckets: vec![Accumulator::default()],
        }
    }

    fn ensure_panel(&mut self, size: u32) {
        let size = size.max(1);
        if size > self.panel_size {
            self.panel_size = size;
            self.buckets
                .resize_with(size as usize, Accumulator::default);
        }
    }

    /// Scores one reviewed run's pre-filter discovery candidates at every threshold `1..=panel`.
    pub(super) fn add_run(
        &mut self,
        case: &QualityCase,
        discovered: &[Discovered],
        result: &ReviewResult,
        panel_size: usize,
    ) {
        let inferred_slots = discovered
            .iter()
            .filter(|d| d.audit.is_none())
            .filter_map(|d| d.slot)
            .map(|s| s + 1)
            .max()
            .unwrap_or(1);
        let panel = u32::try_from(panel_size)
            .unwrap_or(u32::MAX)
            .max(inferred_slots)
            .max(1);
        self.ensure_panel(panel);

        let correctness_clusters = correctness_clusters(discovered);

        let (expected_nits, expected): (Vec<_>, Vec<_>) = case
            .expected
            .findings
            .iter()
            .partition(|f| f.category == "nitpick");
        let all_label_spots: Vec<&Location> = case
            .expected
            .findings
            .iter()
            .flat_map(|f| &f.evidence_locations)
            .collect();
        let nit_spots: Vec<&Location> = expected_nits
            .iter()
            .flat_map(|f| &f.evidence_locations)
            .collect();
        let tolerated_spots: Vec<&Location> = case
            .expected
            .tolerated
            .iter()
            .flat_map(|t| &t.evidence_locations)
            .collect();

        let k1_anchors: Vec<Vec<CodeRef>> = correctness_clusters
            .iter()
            .filter(|(votes, _)| *votes >= 1)
            .map(|(_, a)| a.clone())
            .collect();
        let pool_hits: Vec<bool> = expected
            .iter()
            .map(|e| label_hit_by_clusters(e, &k1_anchors))
            .collect();
        let verifier_hits: Vec<bool> = expected
            .iter()
            .map(|e| label_hit_by_result(e, result))
            .collect();

        let expected_count = u32::try_from(expected.len()).unwrap_or(u32::MAX);
        for k in 1..=self.panel_size {
            let kept: Vec<Vec<CodeRef>> = correctness_clusters
                .iter()
                .filter(|(votes, _)| *votes >= k)
                .map(|(_, a)| a.clone())
                .collect();
            let mut matched = 0u32;
            let mut lost_from_pool = 0u32;
            let mut lost_vs_verifier = 0u32;
            for (idx, label) in expected.iter().enumerate() {
                let hit = label_hit_by_clusters(label, &kept);
                if hit {
                    matched += 1;
                } else {
                    if pool_hits[idx] {
                        lost_from_pool += 1;
                    }

                    if verifier_hits[idx] {
                        lost_vs_verifier += 1;
                    }
                }
            }

            let emitted = u32::try_from(kept.len()).unwrap_or(u32::MAX);
            let labelled = u32::try_from(
                kept.iter()
                    .filter(|anchors| anchors_touch(anchors, &all_label_spots))
                    .count(),
            )
            .unwrap_or(u32::MAX);
            let non_false = kept
                .iter()
                .filter(|anchors| {
                    anchors_touch(anchors, &nit_spots) || anchors_touch(anchors, &tolerated_spots)
                })
                .count();

            let acc = &mut self.buckets[(k - 1) as usize];
            acc.expected_findings += expected_count;
            acc.matched_expected += matched;
            acc.correctness_findings += emitted;
            acc.labelled_findings += labelled;
            if case.variant == CaseDisposition::Safe {
                acc.clean_runs += 1;
                if kept.len() > non_false {
                    acc.clean_runs_with_false_finding += 1;
                }
            }

            acc.true_findings_lost_from_pool += lost_from_pool;
            acc.true_findings_lost_vs_verifier += lost_vs_verifier;
        }
    }

    pub(super) fn finish(self) -> Vec<ThresholdMetrics> {
        let panel_size = self.panel_size;
        self.buckets
            .into_iter()
            .enumerate()
            .map(|(i, acc)| ThresholdMetrics {
                threshold: u32::try_from(i + 1).unwrap_or(u32::MAX),
                panel_size,
                expected_findings: acc.expected_findings,
                matched_expected: acc.matched_expected,
                correctness_findings: acc.correctness_findings,
                labelled_findings: acc.labelled_findings,
                clean_runs: acc.clean_runs,
                clean_runs_with_false_finding: acc.clean_runs_with_false_finding,
                precision: ratio(acc.labelled_findings, acc.correctness_findings),
                recall: ratio(acc.matched_expected, acc.expected_findings),
                clean_false_finding_rate: ratio(acc.clean_runs_with_false_finding, acc.clean_runs),
                true_findings_lost_from_pool: acc.true_findings_lost_from_pool,
                true_findings_lost_vs_verifier: acc.true_findings_lost_vs_verifier,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sych_core::config::parse_yaml;
    use sych_core::{
        CandidateId, CandidateOrigin, CandidateProvenance, Severity, SourceSide, SourceSnapshotId,
        VerificationStatus, decode, sha256,
    };

    fn fixture_result() -> ReviewResult {
        decode(include_str!(
            "../../../../fixtures/core/v1/review-result.json"
        ))
        .expect("fixture result")
    }

    fn code_ref(path: &str, line: u32) -> CodeRef {
        CodeRef {
            snapshot_id: SourceSnapshotId(sha256(b"snap")),
            side: SourceSide::Head,
            path: path.parse().expect("path"),
            blob_oid: format!("sha1:{}", "a".repeat(40)).parse().expect("oid"),
            start_line: line,
            end_line: line,
            content_sha256: sha256(b"line"),
        }
    }

    fn candidate(path: &str, line: u32, slot: u32, claim: &str) -> Candidate {
        Candidate {
            id: CandidateId::new_v7(),
            origin: CandidateOrigin::Model,
            category: FindingCategory::Defect,
            proposed_severity: Severity::High,
            claim: claim.into(),
            causal_chain: Vec::new(),
            anchors: vec![code_ref(path, line)],
            consequences: Vec::new(),
            conditions: Vec::new(),
            refutation: String::new(),
            evidence_ids: Vec::new(),
            obligation_ids: Vec::new(),
            preference_ids: Vec::new(),
            verification_status: VerificationStatus::Pending,
            limitations: Vec::new(),
            verdicts: Vec::new(),
            provenance: Some(CandidateProvenance {
                slot,
                profile: format!("slot-{slot}"),
                model: Some(format!("model-{slot}")),
                attempt_id: None,
            }),
            cluster_id: None,
            supporters: Vec::new(),
            pre_filter: None,
            invariant: None,
        }
    }

    fn case_from_yaml(yaml: &str) -> QualityCase {
        parse_yaml("case.yaml", yaml).expect("case yaml")
    }

    #[test]
    fn tracks_singleton_loss_and_unanimous_false_positive_across_thresholds() {
        let unsafe_case = case_from_yaml(
            r#"
schema_version: 1
id: singleton-unsafe
split: development
language: rust
variant: unsafe
profiles: [correctness]
rationale: "Single reviewer spots real bug."
base: { src/a.rs: "fn f() {}\n" }
head: { src/a.rs: "fn f() { panic!(); }\n" }
expected:
  findings:
    - category: defect
      semantic_target: "panic in f"
      required_condition: "reachable panic"
      evidence_locations:
        - { side: HEAD, path: src/a.rs, start_line: 10, end_line: 10 }
"#,
        );
        let safe_case = case_from_yaml(
            r#"
schema_version: 1
id: guarded-safe
split: development
language: rust
variant: safe
profiles: [correctness]
rationale: "Caller guards input."
base: { src/b.rs: "fn g() {}\n" }
head: { src/b.rs: "fn g() {}\n" }
expected: {}
"#,
        );

        let mut verified_unsafe = fixture_result();
        verified_unsafe.findings[0].category = FindingCategory::Defect;
        verified_unsafe.findings[0].anchors = vec![code_ref("src/a.rs", 10)];

        let mut clean_safe = fixture_result();
        clean_safe.findings.clear();

        let singleton_discovered = vec![
            Discovered {
                batch: vec![0],
                slot: Some(0),
                candidates: vec![candidate("src/a.rs", 10, 0, "real singleton bug")],
                ..Discovered::default()
            },
            Discovered {
                batch: vec![0],
                slot: Some(1),
                ..Discovered::default()
            },
            Discovered {
                batch: vec![0],
                slot: Some(2),
                ..Discovered::default()
            },
        ];

        // All 3 reviewers falsely flag src/b.rs:20 even though the verifier rejects it.
        let unanimous_fp_discovered = vec![
            Discovered {
                batch: vec![0],
                slot: Some(0),
                candidates: vec![candidate("src/b.rs", 20, 0, "missing check")],
                ..Discovered::default()
            },
            Discovered {
                batch: vec![0],
                slot: Some(1),
                candidates: vec![candidate("src/b.rs", 21, 1, "unchecked input")],
                ..Discovered::default()
            },
            Discovered {
                batch: vec![0],
                slot: Some(2),
                candidates: vec![candidate("src/b.rs", 20, 2, "no guard")],
                ..Discovered::default()
            },
        ];

        let mut sweep = VotingSweep::new();
        sweep.add_run(&unsafe_case, &singleton_discovered, &verified_unsafe, 3);
        sweep.add_run(&safe_case, &unanimous_fp_discovered, &clean_safe, 3);
        let thresholds = sweep.finish();
        assert_eq!(thresholds.len(), 3);

        // k = 1: catches singleton (recall 1.0), emits consensus FP too (precision 0.5).
        assert_eq!(thresholds[0].threshold, 1);
        assert_eq!(thresholds[0].matched_expected, 1);
        assert_eq!(thresholds[0].true_findings_lost_from_pool, 0);
        assert_eq!(thresholds[0].true_findings_lost_vs_verifier, 0);
        assert_eq!(thresholds[0].clean_runs_with_false_finding, 1);

        // k = 2 and k = 3: lose the valid singleton while STILL emitting the 3/3 consensus FP!
        for k_idx in [1usize, 2usize] {
            assert_eq!(thresholds[k_idx].matched_expected, 0);
            assert_eq!(thresholds[k_idx].true_findings_lost_from_pool, 1);
            assert_eq!(thresholds[k_idx].true_findings_lost_vs_verifier, 1);
            assert_eq!(thresholds[k_idx].clean_runs_with_false_finding, 1);
            assert_eq!(thresholds[k_idx].precision, Some(0.0));
        }
    }
}
