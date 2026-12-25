use std::collections::BTreeMap;
use std::process::ExitCode;

use serde_json::Value;
use sych_core::SchemaVersion;
use sych_core::eval_quality::{
    ComparisonVerdict, EvalStage, EvalThresholds, LossStage, StageThreshold,
};

use super::verdict::exit_for_verdict;
use super::{Input, build_comparison};
use crate::errors::{EXIT_EVAL_FAILED, EXIT_INVALID, EXIT_NO_RESULT};

fn report(variant: &str, config: Option<&str>, runs: &[(&str, u32)]) -> (String, Input) {
    let expected: u32 = u32::try_from(runs.len()).unwrap_or(0);
    let matched: u32 = runs.iter().map(|(_, m)| *m).sum();
    let runs_json: Vec<Value> = runs
        .iter()
        .map(|(id, matched)| {
            let matched_ids: Vec<String> = if *matched > 0 {
                vec![format!("{id}#d1")]
            } else {
                Vec::new()
            };
            let missed: Vec<Value> = if *matched == 0 {
                vec![serde_json::json!({
                    "case_id": id,
                    "defect_id": format!("{id}#d1"),
                    "stage": "verifier_rejected",
                    "detail": "dropped"
                })]
            } else {
                Vec::new()
            };
            serde_json::json!({
                "id": id,
                "measured": {
                    "matched_expected": matched,
                    "correctness_findings": 1,
                    "labelled_findings": matched,
                    "unknown_kept": null,
                    "matched_defect_ids": matched_ids,
                    "missed_defects": missed
                }
            })
        })
        .collect();
    let recall = if expected > 0 {
        Some(f64::from(matched) / f64::from(expected))
    } else {
        None
    };
    let input = serde_json::from_value(serde_json::json!({
        "suite": "dev",
        "models": "m",
        "variant": variant,
        "runs_per_case": 1,
        "config_sha256": config,
        "totals": {
            "runs": expected,
            "errors": 0,
            "expected_findings": expected,
            "matched_expected": matched,
            "recall": recall,
            "cost_known_micro_usd": 100,
            "latency_ms_p95": 50
        },
        "runs": runs_json
    }))
    .expect("report");
    (variant.into(), input)
}

#[test]
fn lists_cases_that_differ_between_reports_or_repeats() {
    let c = build_comparison(
        vec![
            report(
                "A",
                Some("h"),
                &[("same", 1), ("differs", 1), ("varies", 0)],
            ),
            report(
                "C",
                Some("h"),
                &[("same", 1), ("differs", 0), ("varies", 0), ("varies", 1)],
            ),
        ],
        None,
        None,
    )
    .expect("comparable");
    assert_eq!(c.cases, 3);
    assert_eq!(c.config_sha256.as_deref(), Some("h"));
    assert_eq!(
        c.differing.keys().collect::<Vec<_>>(),
        ["differs", "varies"]
    );
    assert_eq!(c.differing["varies"][1].len(), 2);
    assert_eq!(c.lost_defects.len(), 1);
    assert_eq!(c.lost_defects[0].defect_id, "differs#d1");
    assert_eq!(c.lost_defects[0].stage, LossStage::VerifierRejected);
    assert_eq!(c.gained_defects.len(), 1);
    assert_eq!(c.gained_defects[0].defect_id, "varies#d1");
}

#[test]
fn refuses_other_cases_or_configs_and_keeps_an_unknown_config_unknown() {
    assert!(
        build_comparison(
            vec![
                report("A", None, &[("x", 1)]),
                report("C", None, &[("y", 1)])
            ],
            None,
            None,
        )
        .is_err()
    );
    assert!(
        build_comparison(
            vec![
                report("A", Some("h"), &[("x", 1)]),
                report("C", Some("g"), &[("x", 1)])
            ],
            None,
            None,
        )
        .is_err()
    );
    let c = build_comparison(
        vec![
            report("A", Some("h"), &[("x", 1)]),
            report("C", None, &[("x", 1)]),
        ],
        None,
        None,
    )
    .expect("comparable");
    assert_eq!(c.config_sha256, None);

    let mut single = report("C", Some("cfg-single"), &[("x", 0)]);
    single.1.budget_sha256 = Some("budget-shared".into());
    let mut panel = report("C", Some("cfg-panel"), &[("x", 1)]);
    panel.1.budget_sha256 = Some("budget-shared".into());
    let matched = build_comparison(vec![single, panel], None, None).expect("matched budgets");
    assert_eq!(matched.config_sha256, None);
    assert_eq!(matched.budget_sha256.as_deref(), Some("budget-shared"));
    assert!(matched.differing.contains_key("x"));
}

fn strict_policy() -> EvalThresholds {
    let mut stages = BTreeMap::new();
    stages.insert(
        EvalStage::All,
        StageThreshold {
            min_recall: Some(0.9),
            max_recall_drop: Some(0.05),
            ..StageThreshold::default()
        },
    );
    EvalThresholds {
        schema_version: SchemaVersion,
        suite: Some("dev".into()),
        calibrated_from_revision: None,
        stages,
    }
}

#[test]
fn distinguishes_regression_and_fluctuation() {
    let policy = strict_policy();
    let confirmed = build_comparison(
        vec![
            report("base", Some("h"), &[("a", 1), ("b", 1)]),
            report("cand", Some("h"), &[("a", 1), ("b", 0)]),
        ],
        Some(report("repeat", Some("h"), &[("a", 1), ("b", 0)])),
        Some(&policy),
    )
    .expect("doc");
    assert!(matches!(
        confirmed.verdict,
        ComparisonVerdict::RegressionConfirmed { .. }
    ));
    assert_eq!(
        exit_for_verdict(&confirmed.verdict),
        ExitCode::from(EXIT_EVAL_FAILED)
    );

    let fluctuation = build_comparison(
        vec![
            report("base", Some("h"), &[("a", 1), ("b", 1)]),
            report("cand", Some("h"), &[("a", 1), ("b", 0)]),
        ],
        Some(report("repeat", Some("h"), &[("a", 1), ("b", 1)])),
        Some(&policy),
    )
    .expect("doc");
    assert!(matches!(
        fluctuation.verdict,
        ComparisonVerdict::IsolatedFluctuation { .. }
    ));
    assert_eq!(exit_for_verdict(&fluctuation.verdict), ExitCode::SUCCESS);
}

#[test]
fn distinguishes_outage_incomplete_and_incompatible() {
    let policy = strict_policy();
    let mut outage_cand = report("cand", Some("h"), &[("a", 1), ("b", 1)]);
    outage_cand.1.totals["provider_errors"] = serde_json::json!(2);
    let outage = build_comparison(
        vec![
            report("base", Some("h"), &[("a", 1), ("b", 1)]),
            outage_cand,
        ],
        None,
        Some(&policy),
    )
    .expect("doc");
    assert!(matches!(
        outage.verdict,
        ComparisonVerdict::ProviderOutage { .. }
    ));
    assert_eq!(
        exit_for_verdict(&outage.verdict),
        ExitCode::from(EXIT_NO_RESULT)
    );

    let mut skipped_cand = report("cand", Some("h"), &[("a", 1), ("b", 1)]);
    skipped_cand.1.skipped = vec!["c: spend cap reached".into()];
    let incomplete = build_comparison(
        vec![
            report("base", Some("h"), &[("a", 1), ("b", 1)]),
            skipped_cand,
        ],
        None,
        Some(&policy),
    )
    .expect("doc");
    assert!(matches!(
        incomplete.verdict,
        ComparisonVerdict::IncompleteMeasurement { .. }
    ));
    assert_eq!(
        exit_for_verdict(&incomplete.verdict),
        ExitCode::from(EXIT_EVAL_FAILED)
    );

    let incompatible = build_comparison(
        vec![
            report("base", Some("h1"), &[("a", 1)]),
            report("cand", Some("h2"), &[("a", 1)]),
        ],
        None,
        Some(&policy),
    )
    .expect("doc");
    assert!(matches!(
        incompatible.verdict,
        ComparisonVerdict::IncompatibleBaseline { .. }
    ));
    assert_eq!(
        exit_for_verdict(&incompatible.verdict),
        ExitCode::from(EXIT_INVALID)
    );
}
