//! Discovery-independent replay of active kept regression scenarios (`#362`).
//!
//! Runs relevant active checks on non-fork pull requests whenever server execution is enabled
//! and the profile remains admin-approved, bounded by per-review count and wall-clock limits.
//! Stored scenarios are passed strictly as read-only JSON (`SYCH_FOCUSED_TEST_SPEC`), never
//! interpolated into shell commands, and never grant execution permission on their own.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use sych_adapters::execution::{
    IsolatedRunner, RepeatedScenarioInput, RepeatedScenarioOutcome, run_repeated_scenario,
};
use sych_adapters::git::LocalSnapshot;
use sych_core::config::{CheckRequest, Execution};
use sych_core::kept_checks::{
    KeptCheck, KeptCheckReplayResult, KeptCheckReplayStatus, KeptCheckSkipReason,
    build_reintroduced_finding, classify_replay_decision, select_relevant_checks,
};
use sych_core::runtime_decision::RuntimeDecision;
use sych_core::runtime_obs::ObservationComparison;
use sych_core::{CiFacts, Finding, Redactor, SourceSide};

/// Everything replaying active kept checks produced for one review run.
#[derive(Debug, Default)]
pub(super) struct KeptReplayOutput {
    pub(super) results: Vec<KeptCheckReplayResult>,
    pub(super) findings: Vec<Finding>,
    pub(super) ci_facts: Vec<CiFacts>,
    pub(super) decisions: Vec<RuntimeDecision>,
    pub(super) comparisons: Vec<ObservationComparison>,
    pub(super) gaps: Vec<String>,
}

pub(super) struct KeptReplayInput<'a> {
    pub(super) snapshot: &'a LocalSnapshot,
    pub(super) execution: &'a Execution,
    pub(super) fork: bool,
    pub(super) checks: &'a [KeptCheck],
    pub(super) redactor: &'a Redactor,
    pub(super) runner: &'a dyn IsolatedRunner,
    pub(super) cancel: Option<&'a AtomicBool>,
}

/// Replays every relevant `Active` kept check in `input.checks` against `DIFF_BASE` and `HEAD`,
/// enforcing fork/disabled/revoked-profile refusal and per-review bounds.
pub(super) fn run_relevant(input: &KeptReplayInput<'_>) -> KeptReplayOutput {
    let mut out = KeptReplayOutput::default();
    let relevant = select_relevant_checks(input.checks, &input.snapshot.manifest);
    if relevant.is_empty() {
        return out;
    }

    let max_checks = usize::try_from(input.execution.effective_max_kept_checks()).unwrap_or(5);
    let budget = Duration::from_secs(u64::from(
        input.execution.effective_max_kept_check_seconds(),
    ));
    let started = Instant::now();
    let mut launched = 0usize;

    for check in relevant {
        let elapsed = started.elapsed();
        if let Some((reason, detail)) =
            skip_reason(input, check, launched, max_checks, elapsed, budget)
        {
            record_skip(&mut out, check, reason, &detail);
            continue;
        }

        launched += 1;
        let remaining_ms =
            u64::try_from(budget.saturating_sub(elapsed).as_millis()).unwrap_or(u64::MAX);
        let mut policy = check.scenario.policy.clone();
        policy.max_total_elapsed_ms = policy.max_total_elapsed_ms.min(remaining_ms.max(1));

        let req = CheckRequest {
            profile: check.profile_name.clone(),
            params: BTreeMap::new(),
        };
        let replay_execution = execution_with_saved_seed(input.execution, check);
        let ran = run_repeated_scenario(&RepeatedScenarioInput {
            snapshot: input.snapshot,
            execution: &replay_execution,
            check: &req,
            spec: Some(&check.scenario.focused_test),
            typed_checks: check.scenario.typed_checks.as_ref(),
            policy: &policy,
            expectations: &check.scenario.expectations,
            redactor: input.redactor,
            runner: input.runner,
            cancel: input.cancel,
        });
        match ran {
            Ok(repeated) => record_outcome(&mut out, check, repeated, input.snapshot),
            Err(gap) => {
                record_skip(
                    &mut out,
                    check,
                    KeptCheckSkipReason::ProfileRevoked,
                    &gap.detail,
                );
            }
        }
    }

    out
}

fn skip_reason(
    input: &KeptReplayInput<'_>,
    check: &KeptCheck,
    launched: usize,
    max_checks: usize,
    elapsed: Duration,
    budget: Duration,
) -> Option<(KeptCheckSkipReason, String)> {
    if input.cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Some((
            KeptCheckSkipReason::Cancelled,
            "run was cancelled before replay started".into(),
        ));
    }

    if input.fork {
        return Some((
            KeptCheckSkipReason::ForkRefused,
            "the head is from a fork; kept checks never execute fork code".into(),
        ));
    }

    if !input.execution.enabled {
        return Some((
            KeptCheckSkipReason::ExecutionDisabled,
            "execution is disabled on this server; a saved scenario cannot enable execution".into(),
        ));
    }

    let profile_allowed = input
        .execution
        .allowed_profiles
        .iter()
        .any(|p| p == &check.profile_name)
        && input.execution.profiles.contains_key(&check.profile_name);
    if !profile_allowed {
        return Some((
            KeptCheckSkipReason::ProfileRevoked,
            format!(
                "execution profile `{}` is no longer allowed on this server",
                check.profile_name
            ),
        ));
    }

    if launched >= max_checks || elapsed >= budget {
        return Some((
            KeptCheckSkipReason::BudgetExhausted,
            format!(
                "kept-check replay budget exhausted (limit: {max_checks} checks, {} s)",
                budget.as_secs()
            ),
        ));
    }

    None
}

fn record_skip(
    out: &mut KeptReplayOutput,
    check: &KeptCheck,
    reason: KeptCheckSkipReason,
    detail: &str,
) {
    out.gaps
        .push(format!("KEPT_CHECK_SKIPPED {}: {detail}", check.check_id));
    out.results.push(KeptCheckReplayResult {
        check_id: check.check_id,
        title: check.title.clone(),
        status: KeptCheckReplayStatus::Skipped { reason },
        source_change_number: check.source_change_number,
        source_finding_id: check.source_finding_id,
        source_head_oid: check.source_head_oid.clone(),
        source_run_id: check.source_run_id,
        decision: None,
        evidence_ids: Vec::new(),
        detail: detail.to_owned(),
    });
}

fn execution_with_saved_seed(execution: &Execution, check: &KeptCheck) -> Execution {
    let mut cloned = execution.clone();
    if let Some(seed) = &check.scenario.seed
        && let Some(profile) = cloned.profiles.get_mut(&check.profile_name)
    {
        profile.seed = Some(seed.clone());
    }

    cloned
}

fn record_outcome(
    out: &mut KeptReplayOutput,
    check: &KeptCheck,
    repeated: RepeatedScenarioOutcome,
    snapshot: &LocalSnapshot,
) {
    let head_evidence_ids: Vec<_> = repeated
        .facts
        .iter()
        .filter(|f| f.side != Some(SourceSide::DiffBase))
        .map(CiFacts::evidence_id)
        .collect();
    let status = classify_replay_decision(&repeated.decision);
    let detail = match status {
        KeptCheckReplayStatus::Passed => format!(
            "replayed cleanly ({} base, {} head round(s)): {}",
            repeated.decision.base_attempts,
            repeated.decision.head_attempts,
            repeated.decision.stopping_reason
        ),
        KeptCheckReplayStatus::ReintroducedRegression => {
            let finding = build_reintroduced_finding(
                check,
                &repeated.decision,
                &snapshot.snapshot.id,
                &snapshot.manifest,
                head_evidence_ids,
            );
            out.findings.push(finding);
            repeated.decision.stopping_reason.clone()
        }
        KeptCheckReplayStatus::StaleBaseline => format!(
            "stale baseline: kept expectation now fails on DIFF_BASE ({})",
            repeated.decision.stopping_reason
        ),
        KeptCheckReplayStatus::Inconclusive { reason } => {
            let msg = format!(
                "KEPT_CHECK_INCONCLUSIVE {} ({reason:?}): {}",
                check.check_id, repeated.decision.stopping_reason
            );
            out.gaps.push(msg);
            repeated.decision.stopping_reason.clone()
        }
        KeptCheckReplayStatus::Skipped { .. } => repeated.decision.stopping_reason.clone(),
    };

    if let Some(cmp) = repeated.decision.comparison.clone() {
        out.comparisons.push(cmp);
    }

    for gap in repeated.gaps {
        out.gaps.push(gap.to_string());
    }

    let evidence_ids = repeated.decision.evidence_ids.clone();
    out.results.push(KeptCheckReplayResult {
        check_id: check.check_id,
        title: check.title.clone(),
        status,
        source_change_number: check.source_change_number,
        source_finding_id: check.source_finding_id,
        source_head_oid: check.source_head_oid.clone(),
        source_run_id: check.source_run_id,
        decision: Some(repeated.decision.clone()),
        evidence_ids,
        detail,
    });
    out.decisions.push(repeated.decision);
    out.ci_facts.extend(repeated.facts);
}
