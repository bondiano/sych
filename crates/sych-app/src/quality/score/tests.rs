use std::fs;
use std::path::Path;

use super::*;
use sych_core::eval_quality::LossStage;
use sych_core::{AlsoFinding, Severity};

use crate::quality::Tolerated;
use crate::quality::stages::{Losses, Shown, Spread};

fn case(variant: &str, start: u32, end: u32) -> QualityCase {
    serde_saphyr::from_str(&format!(
        "schema_version: 1\nid: c\nsplit: development\nlanguage: go\nvariant: {variant}\n\
         profiles: [correctness]\nrationale: r\nexpected:\n  obligations:\n    - {{ rule_id: EFFECT-01, expected_status: violated }}\n  \
         findings:\n    - category: defect\n      semantic_target: t\n      required_condition: c\n      \
         evidence_locations:\n        - {{ path: backend/orders/create.go, start_line: {start}, end_line: {end} }}\n"
    ))
    .expect("case")
}

fn score_of(case: &QualityCase, result: &ReviewResult) -> Measured {
    score(case, result, &remarks(result), &[], &Shown::default())
}

fn result() -> ReviewResult {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/core/v1/review-result.json");
    serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("result")
}

#[test]
fn a_finding_matches_a_label_by_overlapping_location_only() {
    let hit = score_of(&case("unsafe", 45, 50), &result());
    assert_eq!((hit.matched_expected, hit.labelled_findings), (1, 1));
    assert_eq!(
        (hit.findings[0].labels.as_slice(), hit.labels.len()),
        (&[0][..], 1)
    );
    assert_eq!(hit.obligations[0].actual, hit.obligations[0].expected);
    let miss = score_of(&case("unsafe", 48, 50), &result());
    assert_eq!((miss.matched_expected, miss.labelled_findings), (0, 0));
    assert_eq!(miss.correctness_findings, 1);
}

#[test]
fn a_nit_label_is_hit_only_by_a_nit_or_improvement() {
    let mut nit = case("safe", 45, 50);
    nit.expected.findings[0].category = "nitpick".into();
    let mut result = result();
    let m = score_of(&nit, &result);
    assert_eq!(
        (m.expected_findings, m.expected_nits, m.matched_nits),
        (0, 1, 0)
    );
    result.findings[0].category = FindingCategory::Nit;
    assert_eq!(score_of(&nit, &result).matched_nits, 1);
}

#[test]
fn a_tolerated_remark_or_an_overrated_nit_is_not_a_false_finding() {
    let mut safe = case("safe", 45, 50);
    safe.expected.findings[0].category = "nitpick".into();
    let run = |case: &QualityCase| {
        let mut totals = Totals::default();
        totals.add(&RunReport {
            id: "c".into(),
            language: "go".into(),
            variant: CaseDisposition::Safe,
            run: 1,
            error: None,
            measured: Some(score_of(case, &result())),
        });
        totals
    };
    let nit = run(&safe);
    assert_eq!((nit.overrated_nits, nit.tolerated_findings), (1, 0));
    assert_eq!(
        (
            nit.clean_runs_with_correctness_finding,
            nit.clean_runs_with_false_finding
        ),
        (1, 0)
    );

    let mut tolerated = case("safe", 1, 2);
    tolerated.expected.findings.clear();
    tolerated.expected.tolerated = safe
        .expected
        .findings
        .drain(..)
        .map(|f| Tolerated {
            semantic_target: f.semantic_target,
            evidence_locations: f.evidence_locations,
        })
        .collect();
    let t = run(&tolerated);
    assert_eq!(
        (t.tolerated_findings, t.clean_runs_with_false_finding),
        (1, 0)
    );

    let mut wrong = case("safe", 1, 2);
    wrong.expected.findings.clear();
    assert_eq!(run(&wrong).clean_runs_with_false_finding, 1);
}

#[test]
fn a_labelled_defect_only_a_dropped_candidate_reached_is_a_verifier_miss() {
    let unsafe_case = case("unsafe", 45, 50);
    let mut result = result();
    let finding = result.findings.remove(0);
    let dropped = [Remark {
        category: FindingCategory::Defect,
        title: "dropped",
        anchors: &finding.anchors,
        status: VerificationStatus::Rejected,
        pre_filter: None,
    }];
    let m = score(&unsafe_case, &result, &[], &dropped, &Shown::default());
    assert_eq!((m.matched_expected, m.verifier_dropped), (0, 1));
    let kept = score(&unsafe_case, &result, &dropped, &dropped, &Shown::default());
    assert_eq!((kept.matched_expected, kept.verifier_dropped), (1, 0));
}

#[test]
fn rates_come_from_runs_and_stay_empty_without_a_base() {
    let mut totals = Totals::default();
    for variant in [CaseDisposition::Safe, CaseDisposition::Unsafe] {
        totals.add(&RunReport {
            id: "c".into(),
            language: "go".into(),
            variant,
            run: 1,
            error: None,
            measured: Some(score_of(&case("unsafe", 45, 50), &result())),
        });
    }
    totals.finish();
    assert_eq!(totals.clean_false_positive_rate, Some(1.0));
    assert_eq!((totals.precision, totals.recall), (Some(1.0), Some(1.0)));
    assert_eq!(totals.unknown_kept_rate, None);
}

#[test]
fn a_missed_defect_counts_at_the_furthest_stage_a_candidate_reached() {
    use VerificationStatus::{Confirmed, Rejected, Unresolved};
    let unsafe_case = case("unsafe", 45, 50);
    let mut result = result();
    let finding = result.findings.remove(0);
    let at = |status| Remark {
        category: FindingCategory::Defect,
        title: "candidate",
        anchors: &finding.anchors,
        status,
        pre_filter: None,
    };
    let losses = |candidates: &[Remark<'_>]| {
        score(&unsafe_case, &result, &[], candidates, &Shown::default()).losses
    };
    let only = |stage: fn(&mut Losses) -> &mut u32| {
        let mut l = Losses::default();
        *stage(&mut l) = 1;
        l
    };
    assert_eq!(losses(&[]), only(|l| &mut l.not_shown));
    assert_eq!(losses(&[at(Rejected)]), only(|l| &mut l.verifier_rejected));
    assert_eq!(
        losses(&[at(Rejected), at(Unresolved)]),
        only(|l| &mut l.verifier_unresolved)
    );
    assert_eq!(
        losses(&[at(Unresolved), at(Confirmed)]),
        only(|l| &mut l.confirmed_unmatched)
    );
    let nit = Remark {
        category: FindingCategory::Nit,
        ..at(Rejected)
    };
    assert_eq!(losses(&[nit]), only(|l| &mut l.not_shown));
    let found = score(
        &unsafe_case,
        &result,
        &[at(Confirmed)],
        &[at(Rejected)],
        &Shown::default(),
    );
    assert_eq!(found.losses, Losses::default());

    let vote_pref = PreFilterDisposition::BelowVoteThreshold {
        votes: 1,
        threshold: 2,
    };
    let vote_dropped = Remark {
        pre_filter: Some(&vote_pref),
        ..at(Rejected)
    };
    let vote_measured = score(
        &unsafe_case,
        &result,
        &[],
        &[vote_dropped],
        &Shown::default(),
    );
    assert_eq!(vote_measured.losses, only(|l| &mut l.vote_filtered));
    assert_eq!(vote_measured.missed_defects.len(), 1);
    assert_eq!(vote_measured.missed_defects[0].defect_id, "c#d1");
    assert_eq!(
        vote_measured.missed_defects[0].stage,
        LossStage::VoteFiltered
    );
}

#[test]
fn a_defect_shown_only_to_searches_that_failed_is_a_discovery_failure() {
    let unsafe_case = case("unsafe", 45, 50);
    let mut result = result();
    let at = result.findings.remove(0).anchors[0].clone();
    let elsewhere = CodeRef {
        start_line: 1,
        end_line: 2,
        ..at.clone()
    };
    let losses = |shown: &Shown<'_>| score(&unsafe_case, &result, &[], &[], shown).losses;
    let failed = Shown {
        all: vec![&at, &elsewhere],
        searched: vec![&elsewhere],
    };
    assert_eq!(losses(&failed).discovery_failed, 1);
    assert_eq!(losses(&failed).not_discovered, 0);
    let searched = Shown {
        all: vec![&at],
        searched: vec![&at],
    };
    assert_eq!(losses(&searched).not_discovered, 1, "searched and missed");
    let unshown = Shown {
        all: vec![&elsewhere],
        searched: Vec::new(),
    };
    assert_eq!(losses(&unshown).not_shown, 1, "never shown");
    assert_eq!(losses(&unshown).not_discovered, 0);
}

#[test]
fn an_obligation_unknown_for_its_context_is_counted() {
    let mut result = result();
    assert_eq!(
        score_of(&case("unsafe", 45, 50), &result).context_limited,
        0
    );
    result.obligations[0].status = ObligationStatus::Unknown {
        reason_code: "CONTEXT_LIMIT".into(),
        next_evidence_needed: "a smaller unit".into(),
    };
    assert_eq!(
        score_of(&case("unsafe", 45, 50), &result).context_limited,
        1
    );
}

#[test]
fn the_spread_is_taken_over_the_runs_that_have_a_rate() {
    let totals = |start| {
        let mut t = Totals::default();
        t.add(&RunReport {
            id: "c".into(),
            language: "go".into(),
            variant: CaseDisposition::Unsafe,
            run: 1,
            error: None,
            measured: Some(score_of(&case("unsafe", start, 50), &result())),
        });
        t.finish();
        t
    };
    let spread = serde_json::to_value(Spread::of(&[totals(45), totals(48)])).expect("json");
    assert_eq!(
        spread["recall"],
        serde_json::json!({"min": 0.0, "mean": 0.5, "max": 1.0})
    );
    assert!(spread["unknown_kept_rate"].is_null());
}

#[test]
fn a_finding_merged_into_another_still_counts_for_recall_not_precision() {
    let unsafe_case = case("unsafe", 45, 50);
    let mut result = result();
    let mut kept = result.findings[0].clone();
    let absorbed = kept.anchors.clone();
    kept.anchors = vec![kept.anchors[0].clone()];
    kept.anchors[0].start_line = 1;
    kept.anchors[0].end_line = 2;
    kept.also = vec![AlsoFinding {
        category: FindingCategory::Defect,
        severity: kept.severity,
        title: "absorbed".into(),
        explanation: String::new(),
        triggering_conditions: Vec::new(),
        consequence: String::new(),
        anchors: absorbed,
    }];
    result.findings = vec![kept];
    let m = score_of(&unsafe_case, &result);
    assert_eq!((m.matched_expected, m.correctness_findings), (1, 1));
    assert_eq!(m.labelled_findings, 0, "the published finding is elsewhere");
    assert_eq!(m.losses, Losses::default());
}

#[test]
fn a_nit_merged_into_another_finding_still_counts_for_nit_recall() {
    let mut nit = case("safe", 45, 50);
    nit.expected.findings[0].category = "nitpick".into();
    let mut result = result();
    let mut kept = result.findings[0].clone();
    let absorbed = kept.anchors.clone();
    kept.anchors = vec![kept.anchors[0].clone()];
    kept.anchors[0].start_line = 1;
    kept.anchors[0].end_line = 2;
    kept.also = vec![AlsoFinding {
        category: FindingCategory::Nit,
        severity: Severity::Low,
        title: "absorbed nit".into(),
        explanation: String::new(),
        triggering_conditions: Vec::new(),
        consequence: String::new(),
        anchors: absorbed,
    }];
    result.findings = vec![kept];
    let m = score_of(&nit, &result);
    assert_eq!((m.expected_nits, m.matched_nits, m.nits), (1, 1, 0));
}

#[test]
fn latency_totals_compute_nearest_rank_p50_and_p95() {
    let c = case("safe", 1, 2);
    let r = result();
    let mut totals = Totals::default();
    for (idx, ms) in [
        100u64, 200, 300, 400, 500, 600, 700, 800, 900, 1000, 1100, 1200, 1300, 1400, 1500, 1600,
        1700, 1800, 1900, 5000,
    ]
    .into_iter()
    .enumerate()
    {
        let mut m = score_of(&c, &r);
        m.duration_ms = ms;
        totals.add(&RunReport {
            id: format!("c-{idx}"),
            language: "rust".into(),
            variant: CaseDisposition::Safe,
            run: 1,
            error: None,
            measured: Some(m),
        });
    }
    totals.finish();
    assert_eq!(totals.latency_ms_p50, Some(1000));
    assert_eq!(totals.latency_ms_p95, Some(1900));
    assert_eq!(totals.latency_ms_mean, Some(24000 / 20));
}
