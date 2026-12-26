//! Source-free Markdown summary rendering for `sych eval compare`.

use std::fmt::Write as _;

use sych_core::eval_quality::{ComparisonVerdict, EvalComparisonDocument};

fn write_verdict_details(out: &mut String, verdict: &ComparisonVerdict) {
    match verdict {
        ComparisonVerdict::RegressionConfirmed { regressions } => {
            let _ = writeln!(out, "### Confirmed regressions");
            for r in regressions {
                let _ = writeln!(
                    out,
                    "- `{}` `{}`: {} → {} (threshold {}): {}",
                    r.stage, r.metric, r.baseline, r.candidate, r.threshold, r.detail
                );
            }
        }
        ComparisonVerdict::IsolatedFluctuation { warnings } => {
            let _ = writeln!(out, "### Isolated fluctuation (recovered on repeat)");
            for w in warnings {
                let _ = writeln!(
                    out,
                    "- `{}` `{}`: {} → {} (threshold {})",
                    w.stage, w.metric, w.baseline, w.candidate, w.threshold
                );
            }
        }
        ComparisonVerdict::ProviderOutage { detail, .. }
        | ComparisonVerdict::IncompleteMeasurement { detail, .. } => {
            let _ = writeln!(out, "> {detail}");
        }
        ComparisonVerdict::IncompatibleBaseline { reasons } => {
            let _ = writeln!(out, "### Baseline incompatibility");
            for r in reasons {
                let _ = writeln!(out, "- {r}");
            }
        }
        ComparisonVerdict::Pass => {}
    }
}

/// Renders an aggregate, source-free Markdown summary suitable for `$GITHUB_STEP_SUMMARY`.
#[must_use]
pub fn render_markdown(doc: &EvalComparisonDocument) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "## Sych Eval Quality Comparison (`{}`)", doc.stage);
    let _ = writeln!(out);
    let _ = writeln!(out, "- **Suite:** `{}` ({} cases)", doc.suite, doc.cases);
    let verdict_label = match &doc.verdict {
        ComparisonVerdict::Pass => "PASS",
        ComparisonVerdict::RegressionConfirmed { .. } => "REGRESSION_CONFIRMED",
        ComparisonVerdict::IsolatedFluctuation { .. } => "ISOLATED_FLUCTUATION",
        ComparisonVerdict::ProviderOutage { .. } => "PROVIDER_OUTAGE",
        ComparisonVerdict::IncompatibleBaseline { .. } => "INCOMPATIBLE_BASELINE",
        ComparisonVerdict::IncompleteMeasurement { .. } => "INCOMPLETE_MEASUREMENT",
    };
    let _ = writeln!(out, "- **Verdict:** `{verdict_label}`");
    let _ = writeln!(out);

    if !doc.stage_deltas.is_empty() {
        let _ = writeln!(
            out,
            "| Stage | Recall (base → cand) | Clean FP (base → cand) | Cost μUSD (base → cand) | p95 ms (base → cand) |"
        );
        let _ = writeln!(out, "|---|---:|---:|---:|---:|");
        let fmt_rate =
            |r: Option<f64>| r.map_or_else(|| "n/a".into(), |v| format!("{:.1}%", v * 100.0));
        let fmt_ms = |m: Option<u64>| m.map_or_else(|| "n/a".into(), |v| v.to_string());
        for d in &doc.stage_deltas {
            let _ = writeln!(
                out,
                "| `{}` | {} → {} | {} → {} | {} → {} | {} → {} |",
                d.stage,
                fmt_rate(d.baseline_recall),
                fmt_rate(d.candidate_recall),
                fmt_rate(d.baseline_clean_false_positive_rate),
                fmt_rate(d.candidate_clean_false_positive_rate),
                d.baseline_cost_known_micro_usd,
                d.candidate_cost_known_micro_usd,
                fmt_ms(d.baseline_latency_ms_p95),
                fmt_ms(d.candidate_latency_ms_p95),
            );
        }
        let _ = writeln!(out);
    }

    if !doc.lost_defects.is_empty() {
        let _ = writeln!(out, "### Lost defects");
        for item in &doc.lost_defects {
            let _ = writeln!(
                out,
                "- `{}` (`{}`) — stage `{}`: {}",
                item.defect_id, item.case_id, item.stage, item.detail
            );
        }
        let _ = writeln!(out);
    }

    if !doc.gained_defects.is_empty() {
        let _ = writeln!(out, "### Gained defects");
        for item in &doc.gained_defects {
            let _ = writeln!(
                out,
                "- `{}` (`{}`) — previously `{}`",
                item.defect_id, item.case_id, item.stage
            );
        }
        let _ = writeln!(out);
    }

    if !doc.differing.is_empty() {
        let _ = writeln!(out, "### Case-level differences");
        for case_id in doc.differing.keys() {
            let _ = writeln!(out, "- `{case_id}`");
        }
        let _ = writeln!(out);
    }

    write_verdict_details(&mut out, &doc.verdict);
    out
}
