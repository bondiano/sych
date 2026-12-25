//! Compatibility validation, outage/incomplete checks, threshold evaluation and CI exit codes.

use std::collections::BTreeSet;
use std::process::ExitCode;

use sych_core::eval_quality::{
    ComparisonVerdict, EvalStage, EvalThresholds, StageRegression, StageSummary, StageThreshold,
};

use super::{Input, read_compat_clone, summary_from_input};
use crate::errors::{EXIT_EVAL_FAILED, EXIT_INVALID, EXIT_NO_RESULT};

const THRESHOLD_EPS: f64 = 1e-9;

pub(super) struct VerdictContext<'a> {
    pub(super) stage: EvalStage,
    pub(super) baseline: &'a (String, Input),
    pub(super) base_summary: &'a StageSummary,
    pub(super) cand_input: &'a Input,
    pub(super) cand_summary: &'a StageSummary,
    pub(super) thresholds: Option<&'a EvalThresholds>,
}

pub(super) fn compatibility_errors(inputs: &[(String, Input)]) -> Vec<String> {
    let mut reasons = Vec::new();
    let first = &inputs[0].1;
    let ids = |i: &Input| i.runs.iter().map(|r| r.id.clone()).collect::<BTreeSet<_>>();
    let cases = ids(first);
    let mut config_hashes = BTreeSet::new();
    let mut budget_hashes = BTreeSet::new();
    let mut suite_hashes = BTreeSet::new();
    let mut all_have_budget = true;

    for (path, input) in inputs {
        if input.suite != first.suite {
            reasons.push(format!(
                "{path}: suite `{}` differs from baseline `{}`",
                input.suite, first.suite
            ));
        }

        if input.stage != first.stage {
            reasons.push(format!(
                "{path}: stage `{}` differs from baseline `{}`",
                input.stage, first.stage
            ));
        }

        if ids(input) != cases {
            reasons.push(format!("{path}: case set differs from {}", inputs[0].0));
        }

        config_hashes.insert(input.config_sha256.clone());
        match &input.budget_sha256 {
            Some(hash) => {
                budget_hashes.insert(hash.clone());
            }
            None => all_have_budget = false,
        }
        if let Some(hash) = &input.suite_sha256 {
            suite_hashes.insert(hash.clone());
        }
    }

    let budgets_matched = all_have_budget && budget_hashes.len() == 1;
    if !budgets_matched && config_hashes.iter().flatten().count() > 1 {
        reasons.push("reports were measured under different configs, so different budgets".into());
    }

    if all_have_budget && budget_hashes.len() > 1 {
        reasons.push("reports were measured under different budgets".into());
    }

    if suite_hashes.len() > 1 {
        reasons.push("reports were measured against different suite/input digests".into());
    }

    reasons
}

fn check_outage(input: &Input, summary: &StageSummary) -> Option<(u32, String)> {
    let run_outage = input.runs.iter().any(|r| {
        r.error.as_deref().is_some_and(|e| {
            let low = e.to_ascii_lowercase();
            low.contains("provider")
                || low.contains("timeout")
                || low.contains("rate limit")
                || low.contains("quota")
                || low.contains("unavailable")
                || low.contains("503")
                || low.contains("502")
        })
    });
    if summary.provider_errors > 0 || run_outage {
        let count = summary.provider_errors.max(u32::from(run_outage));
        return Some((
            count,
            format!("candidate encountered {count} provider error(s); cannot evaluate quality"),
        ));
    }

    None
}

fn check_incomplete(
    input: &Input,
    summary: &StageSummary,
) -> Option<(Vec<String>, Vec<String>, String)> {
    let failed_cases: Vec<String> = input
        .runs
        .iter()
        .filter(|r| r.measured.is_none() || r.error.is_some())
        .map(|r| r.id.clone())
        .collect();
    if summary.runs == 0 || !failed_cases.is_empty() || !input.skipped.is_empty() {
        let detail = if summary.runs == 0 {
            "zero measured runs recorded; missing measurements never count as pass".to_owned()
        } else {
            format!(
                "{} failed run(s) and {} skipped case(s); missing measurements never count as pass",
                failed_cases.len(),
                input.skipped.len()
            )
        };
        return Some((failed_cases, input.skipped.clone(), detail));
    }

    None
}

fn check_recall_bounds(
    stage: EvalStage,
    base: &StageSummary,
    cand: &StageSummary,
    threshold: &StageThreshold,
    out: &mut Vec<StageRegression>,
) {
    if let Some(min_recall) = threshold.min_recall {
        match cand.recall {
            Some(r) if r + THRESHOLD_EPS < min_recall => out.push(StageRegression {
                stage,
                metric: "recall".into(),
                baseline: base
                    .recall
                    .map_or_else(|| "n/a".into(), |v| format!("{v:.4}")),
                candidate: format!("{r:.4}"),
                threshold: format!(">= {min_recall:.4}"),
                detail: format!("recall {r:.4} fell below minimum {min_recall:.4}"),
            }),
            None if cand.expected_findings > 0 => out.push(StageRegression {
                stage,
                metric: "recall".into(),
                baseline: base
                    .recall
                    .map_or_else(|| "n/a".into(), |v| format!("{v:.4}")),
                candidate: "n/a".into(),
                threshold: format!(">= {min_recall:.4}"),
                detail: "recall measurement missing".into(),
            }),
            _ => {}
        }
    }

    if let (Some(max_drop), Some(b), Some(c)) =
        (threshold.max_recall_drop, base.recall, cand.recall)
        && (b - c) > max_drop + THRESHOLD_EPS
    {
        out.push(StageRegression {
            stage,
            metric: "recall_drop".into(),
            baseline: format!("{b:.4}"),
            candidate: format!("{c:.4}"),
            threshold: format!("drop <= {max_drop:.4}"),
            detail: format!("recall dropped by {:.4} (limit {max_drop:.4})", b - c),
        });
    }
}

fn check_fp_and_cost_bounds(
    stage: EvalStage,
    base: &StageSummary,
    cand: &StageSummary,
    threshold: &StageThreshold,
    out: &mut Vec<StageRegression>,
) {
    if let (Some(max_fp), Some(c)) = (
        threshold.max_clean_false_positive_rate,
        cand.clean_false_positive_rate,
    ) && c > max_fp + THRESHOLD_EPS
    {
        out.push(StageRegression {
            stage,
            metric: "clean_false_positive_rate".into(),
            baseline: base
                .clean_false_positive_rate
                .map_or_else(|| "n/a".into(), |v| format!("{v:.4}")),
            candidate: format!("{c:.4}"),
            threshold: format!("<= {max_fp:.4}"),
            detail: format!("clean false-positive rate {c:.4} exceeded {max_fp:.4}"),
        });
    }

    if let (Some(max_inc), Some(b), Some(c)) = (
        threshold.max_clean_fp_increase,
        base.clean_false_positive_rate,
        cand.clean_false_positive_rate,
    ) && (c - b) > max_inc + THRESHOLD_EPS
    {
        out.push(StageRegression {
            stage,
            metric: "clean_fp_increase".into(),
            baseline: format!("{b:.4}"),
            candidate: format!("{c:.4}"),
            threshold: format!("increase <= {max_inc:.4}"),
            detail: format!(
                "clean false-positive rate increased by {:.4} (limit {max_inc:.4})",
                c - b
            ),
        });
    }

    if let Some(max_cost) = threshold.max_cost_micro_usd
        && cand.cost_known_micro_usd > max_cost
    {
        out.push(StageRegression {
            stage,
            metric: "cost_known_micro_usd".into(),
            baseline: base.cost_known_micro_usd.to_string(),
            candidate: cand.cost_known_micro_usd.to_string(),
            threshold: format!("<= {max_cost}"),
            detail: format!(
                "cost {} micro-USD exceeded cap {max_cost}",
                cand.cost_known_micro_usd
            ),
        });
    }

    if let (Some(max_p95), Some(c)) = (threshold.max_latency_p95_ms, cand.latency_ms_p95)
        && c > max_p95
    {
        out.push(StageRegression {
            stage,
            metric: "latency_ms_p95".into(),
            baseline: base
                .latency_ms_p95
                .map_or_else(|| "n/a".into(), |v| v.to_string()),
            candidate: c.to_string(),
            threshold: format!("<= {max_p95} ms"),
            detail: format!("p95 latency {c} ms exceeded {max_p95} ms"),
        });
    }
}

fn evaluate_threshold(
    stage: EvalStage,
    base: &StageSummary,
    cand: &StageSummary,
    threshold: &StageThreshold,
) -> Vec<StageRegression> {
    let mut out = Vec::new();
    check_recall_bounds(stage, base, cand, threshold, &mut out);
    check_fp_and_cost_bounds(stage, base, cand, threshold, &mut out);
    out
}

pub(super) fn resolve_verdict(
    ctx: &VerdictContext<'_>,
    reasons: Vec<String>,
    repeat: Option<(String, Input)>,
) -> ComparisonVerdict {
    if !reasons.is_empty() {
        return ComparisonVerdict::IncompatibleBaseline { reasons };
    }

    if let Some((provider_errors, detail)) = check_outage(ctx.cand_input, ctx.cand_summary) {
        return ComparisonVerdict::ProviderOutage {
            provider_errors,
            detail,
        };
    }

    if let Some((missing_cases, skipped, detail)) =
        check_incomplete(ctx.cand_input, ctx.cand_summary)
    {
        return ComparisonVerdict::IncompleteMeasurement {
            missing_cases,
            skipped,
            detail,
        };
    }

    let Some(stage_threshold) = ctx
        .thresholds
        .and_then(|policy| policy.stages.get(&ctx.stage))
    else {
        return ComparisonVerdict::Pass;
    };
    let breaches = evaluate_threshold(
        ctx.stage,
        ctx.base_summary,
        ctx.cand_summary,
        stage_threshold,
    );
    if breaches.is_empty() {
        return ComparisonVerdict::Pass;
    }

    let Some((repeat_path, repeat_input)) = repeat else {
        return ComparisonVerdict::RegressionConfirmed {
            regressions: breaches,
        };
    };
    let repeat_reasons = compatibility_errors(&[
        (ctx.baseline.0.clone(), read_compat_clone(&ctx.baseline.1)),
        (repeat_path, read_compat_clone(&repeat_input)),
    ]);
    if !repeat_reasons.is_empty() {
        return ComparisonVerdict::IncompatibleBaseline {
            reasons: repeat_reasons,
        };
    }

    let repeat_summary = summary_from_input(&repeat_input);
    if let Some((provider_errors, detail)) = check_outage(&repeat_input, &repeat_summary) {
        return ComparisonVerdict::ProviderOutage {
            provider_errors,
            detail,
        };
    }

    if let Some((missing_cases, skipped, detail)) = check_incomplete(&repeat_input, &repeat_summary)
    {
        return ComparisonVerdict::IncompleteMeasurement {
            missing_cases,
            skipped,
            detail,
        };
    }

    if evaluate_threshold(
        ctx.stage,
        ctx.base_summary,
        &repeat_summary,
        stage_threshold,
    )
    .is_empty()
    {
        ComparisonVerdict::IsolatedFluctuation { warnings: breaches }
    } else {
        ComparisonVerdict::RegressionConfirmed {
            regressions: breaches,
        }
    }
}

pub(super) fn exit_for_verdict(verdict: &ComparisonVerdict) -> ExitCode {
    match verdict {
        ComparisonVerdict::Pass | ComparisonVerdict::IsolatedFluctuation { .. } => {
            ExitCode::SUCCESS
        }
        ComparisonVerdict::RegressionConfirmed { .. }
        | ComparisonVerdict::IncompleteMeasurement { .. } => ExitCode::from(EXIT_EVAL_FAILED),
        ComparisonVerdict::ProviderOutage { .. } => ExitCode::from(EXIT_NO_RESULT),
        ComparisonVerdict::IncompatibleBaseline { .. } => ExitCode::from(EXIT_INVALID),
    }
}
