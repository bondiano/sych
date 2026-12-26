//! Markdown rendering of structured `DIFF_BASE` vs `HEAD` runtime observation comparisons and
//! multi-round stability decisions.

use std::fmt::Write;

use sych_core::kept_checks::{KeptCheckReplayResult, KeptCheckReplayStatus};
use sych_core::runtime_decision::{RuntimeDecision, RuntimeVerdict};
use sych_core::runtime_obs::{
    EventSequenceDiff, ObservationComparison, ObservationDiff, ObservedEvent, ScalarDiff,
};

use super::{md, md_code, tag};

pub(super) fn kept_checks_markdown(out: &mut String, results: &[KeptCheckReplayResult]) {
    if results.is_empty() {
        return;
    }

    out.push_str("\n## Kept regression checks\n\n");
    for item in results {
        let status = match item.status {
            KeptCheckReplayStatus::Passed => "PASSED".to_owned(),
            KeptCheckReplayStatus::ReintroducedRegression => "REINTRODUCED_REGRESSION".to_owned(),
            KeptCheckReplayStatus::StaleBaseline => "STALE_BASELINE".to_owned(),
            KeptCheckReplayStatus::Inconclusive { reason } => {
                format!("INCONCLUSIVE ({})", tag(&reason))
            }
            KeptCheckReplayStatus::Skipped { reason } => format!("SKIPPED ({})", tag(&reason)),
        };
        let origin = match item.source_change_number {
            Some(pr) => format!("PR \\#{pr}, finding `{}`", item.source_finding_id),
            None => format!("finding `{}`", item.source_finding_id),
        };
        let _ = writeln!(
            out,
            "- **{status}** `{}` ({origin}): {}",
            item.check_id,
            md(&item.title)
        );
        let _ = writeln!(out, "  - detail: {}", md(&item.detail));
        if !item.evidence_ids.is_empty() {
            let ids: Vec<String> = item.evidence_ids.iter().map(ToString::to_string).collect();
            let _ = writeln!(out, "  - evidence: {}", ids.join(", "));
        }
    }
}

pub(super) fn runtime_observations(
    out: &mut String,
    comparisons: &[ObservationComparison],
    decisions: &[RuntimeDecision],
) {
    if comparisons.is_empty() && decisions.is_empty() {
        return;
    }

    out.push_str("\n## Runtime observations\n\n");
    for cmp in comparisons {
        render_comparison(out, cmp);
    }
    if !decisions.is_empty() {
        out.push_str("\n### Stability decisions\n\n");
        for decision in decisions {
            render_decision(out, decision);
        }
    }
}

fn render_decision(out: &mut String, decision: &RuntimeDecision) {
    let scenario = decision
        .head_identity
        .as_ref()
        .or(decision.base_identity.as_ref())
        .map_or("unknown", |i| i.scenario_id.as_str());
    let verdict_label = match decision.verdict {
        RuntimeVerdict::StableEqual => "STABLE_EQUAL".to_owned(),
        RuntimeVerdict::StableChangeNoRegression => "STABLE_CHANGE_NO_REGRESSION".to_owned(),
        RuntimeVerdict::ConfirmedRegression => "CONFIRMED_REGRESSION".to_owned(),
        RuntimeVerdict::PreExistingFailure => "PRE_EXISTING_FAILURE".to_owned(),
        RuntimeVerdict::FlakyBase => "FLAKY_BASE".to_owned(),
        RuntimeVerdict::FlakyHead => "FLAKY_HEAD".to_owned(),
        RuntimeVerdict::Inconclusive { reason } => format!("INCONCLUSIVE ({})", tag(&reason)),
    };
    let _ = writeln!(
        out,
        "- **{}** {} (base rounds: {}, head rounds: {}, elapsed: {} ms)",
        verdict_label,
        md_code(scenario),
        decision.base_attempts,
        decision.head_attempts,
        decision.total_elapsed_ms
    );
    let _ = writeln!(
        out,
        "  - stopping reason: {}",
        md(&decision.stopping_reason)
    );
    for violation in &decision.violated_expectations {
        let _ = writeln!(
            out,
            "  - violated expectation [{}]: {} (actual: {})",
            md_code(&violation.observation_id),
            md(&violation.description),
            md_code(&violation.actual)
        );
    }
    for audit in &decision.masked_fields {
        let state = if audit.masked { "masked" } else { "refused" };
        let _ = writeln!(
            out,
            "  - volatile field {}.{} ({state}): {}",
            md_code(&audit.observation_id),
            md_code(&audit.field),
            md(&audit.reason)
        );
    }
    if !decision.evidence_ids.is_empty() {
        let ids: Vec<String> = decision
            .evidence_ids
            .iter()
            .map(ToString::to_string)
            .collect();
        let _ = writeln!(out, "  - evidence: {}", ids.join(", "));
    }
}

fn render_comparison(out: &mut String, cmp: &ObservationComparison) {
    let scenario = cmp
        .head_identity
        .as_ref()
        .or(cmp.base_identity.as_ref())
        .map_or("unknown", |i| i.scenario_id.as_str());
    let profile = cmp
        .head_identity
        .as_ref()
        .or(cmp.base_identity.as_ref())
        .map_or("unknown", |i| i.profile_name.as_str());
    let _ = writeln!(
        out,
        "- **{}** {} (profile {})",
        tag(&cmp.status),
        md_code(scenario),
        md_code(profile)
    );
    if let Some(base) = &cmp.base_identity {
        let _ = writeln!(
            out,
            "  - diff base: `{}` (side {}, image {}, input `{}`, env `{}`{})",
            base.commit_oid,
            tag(&base.side),
            md_code(&base.runner_image_digest),
            base.input_digest,
            base.environment_digest,
            base.seed
                .as_deref()
                .map_or_else(String::new, |s| format!(", seed {}", md_code(s)))
        );
    }

    if let Some(head) = &cmp.head_identity {
        let _ = writeln!(
            out,
            "  - head: `{}` (side {}, image {}, input `{}`, env `{}`{})",
            head.commit_oid,
            tag(&head.side),
            md_code(&head.runner_image_digest),
            head.input_digest,
            head.environment_digest,
            head.seed
                .as_deref()
                .map_or_else(String::new, |s| format!(", seed {}", md_code(s)))
        );
    }

    if cmp.base_evidence_id.is_some() || cmp.head_evidence_id.is_some() {
        let base_ev = cmp
            .base_evidence_id
            .map_or_else(|| "none".into(), |id| id.to_string());
        let head_ev = cmp
            .head_evidence_id
            .map_or_else(|| "none".into(), |id| id.to_string());
        let _ = writeln!(out, "  - evidence: base `{base_ev}`, head `{head_ev}`");
    }

    if cmp.truncated {
        out.push_str("  - truncated: yes\n");
    }

    for note in &cmp.truncation_notes {
        let _ = writeln!(out, "  - truncation note: {}", md(note));
    }

    for diff in &cmp.diffs {
        render_diff(out, diff);
    }

    for gap in &cmp.gaps {
        let obs_part = gap
            .observation_id
            .as_deref()
            .map_or_else(String::new, |id| format!(" [{}]", md_code(id)));
        let _ = writeln!(
            out,
            "  - gap `{}`{obs_part}: {}",
            tag(&gap.code),
            md(&gap.detail)
        );
    }
}

fn render_diff(out: &mut String, diff: &ObservationDiff) {
    let _ = writeln!(out, "  - observation {}", md_code(&diff.observation_id));
    if diff.exit_code_base.is_some() || diff.exit_code_head.is_some() {
        let _ = writeln!(
            out,
            "    - exit code: base {:?} -> head {:?}",
            diff.exit_code_base, diff.exit_code_head
        );
    }

    for sd in &diff.scalar_diffs {
        match sd {
            ScalarDiff::Added { field, head } => {
                let _ = writeln!(
                    out,
                    "    - scalar {} added: head {}",
                    md_code(field),
                    md_code(&head.to_string())
                );
            }
            ScalarDiff::Removed { field, base } => {
                let _ = writeln!(
                    out,
                    "    - scalar {} removed: base {}",
                    md_code(field),
                    md_code(&base.to_string())
                );
            }
            ScalarDiff::Changed { field, base, head } => {
                let _ = writeln!(
                    out,
                    "    - scalar {}: base {} -> head {}",
                    md_code(field),
                    md_code(&base.to_string()),
                    md_code(&head.to_string())
                );
            }
        }
    }

    if let Some(ed) = &diff.event_diff {
        render_event_diff(out, ed);
    }

    for note in &diff.truncation_notes {
        let _ = writeln!(out, "    - truncation note: {}", md(note));
    }
}

fn render_event_diff(out: &mut String, ed: &EventSequenceDiff) {
    let trunc = if ed.truncated { " (truncated)" } else { "" };
    let _ = writeln!(
        out,
        "    - events `{}` at index {} (base {}, head {}){trunc}",
        tag(&ed.kind),
        ed.first_divergent_index,
        ed.base_len,
        ed.head_len
    );
    let fmt_events = |events: &[ObservedEvent]| -> String {
        events
            .iter()
            .map(|e| {
                if e.attributes.is_empty() {
                    e.name.clone()
                } else {
                    let attrs: Vec<String> = e
                        .attributes
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect();
                    format!("{}({})", e.name, attrs.join(", "))
                }
            })
            .collect::<Vec<_>>()
            .join(" -> ")
    };
    let _ = writeln!(
        out,
        "      - base: {}",
        md_code(&fmt_events(&ed.base_events))
    );
    let _ = writeln!(
        out,
        "      - head: {}",
        md_code(&fmt_events(&ed.head_events))
    );
}
