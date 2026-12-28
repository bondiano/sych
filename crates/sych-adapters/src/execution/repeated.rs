//! Repeated multi-round runtime scenario execution driven by [`decide_runtime_rounds`].
//!
//! Runs each requested round in a clean workspace with `SYCH_OBSERVATION_ROUND` and
//! `SYCH_OBSERVATION_SEED`, stops immediately on cancellation/superseding/budget caps, and
//! returns both the terminal [`RuntimeDecision`] and the offline-replayable [`SavedRoundSequence`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use sych_core::config::{CheckRequest, Execution, ExecutionProfile};
use sych_core::expectation_oracle::BaselineMode;
use sych_core::invariants::FocusedTestSpec;
use sych_core::runtime_decision::{
    ComparisonPolicy, DecisionStep, RoundOutcome, RoundRecord, RunBudgetState, RuntimeDecision,
    RuntimeExpectation, SavedRoundSequence, decide_runtime_rounds,
};
use sych_core::runtime_env::EnvironmentRecipe;
use sych_core::typed_checks::{TypedCheckPlan, TypedChecksProfile};
use sych_core::{
    CiFacts, CiFormat, CiGap, Redactor, SchemaVersion, SourceSide, canonical_sha256, sha256,
};

use crate::git::LocalSnapshot;

use super::dispatch::classify_dispatch_gap;
use super::env_prepare::load_approved_recipe;
use super::run::{RunContext, SideError};
use super::runner::{CANCELLED_PREFIX, CapturedArtifact, IsolatedRunner, RESET_FAILED_PREFIX};
use super::typed_checks::validate_profile_and_plan;

/// Inputs to [`run_repeated_scenario`] (shared by profile stability checks and `#362` replay).
pub struct RepeatedScenarioInput<'a> {
    pub snapshot: &'a LocalSnapshot,
    pub execution: &'a Execution,
    pub check: &'a CheckRequest,
    pub spec: Option<&'a FocusedTestSpec>,
    pub typed_checks: Option<&'a TypedCheckPlan>,
    pub policy: &'a ComparisonPolicy,
    pub expectations: &'a [RuntimeExpectation],
    pub redactor: &'a Redactor,
    pub runner: &'a dyn IsolatedRunner,
    pub cancel: Option<&'a AtomicBool>,
}

/// Output of one bounded multi-round scenario run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepeatedScenarioOutcome {
    pub decision: RuntimeDecision,
    pub sequence: SavedRoundSequence,
    pub facts: Vec<CiFacts>,
    pub browser_artifacts: Vec<CapturedArtifact>,
    pub gaps: Vec<CiGap>,
}

/// Executes a validated profile/scenario across bounded `DIFF_BASE` and `HEAD` rounds via
/// [`decide_runtime_rounds`], respecting authorization, clean-seed resets, and cooperative
/// cancellation.
///
/// # Errors
/// Returns a [`CiGap`] when the profile is disabled, disallowed, missing, or misconfigured.
pub fn run_repeated_scenario(
    input: &RepeatedScenarioInput<'_>,
) -> Result<RepeatedScenarioOutcome, CiGap> {
    run_derived_scenario_rounds(input, BaselineMode::Required)
}

/// Executes a validated profile/scenario across bounded `DIFF_BASE` and `HEAD` rounds, also
/// supporting [`BaselineMode::OptionalForNewOperation`] where a missing `DIFF_BASE` endpoint
/// proceeds to `policy.confirm_head_rounds` isolated `HEAD` confirmation rounds (`#370`).
///
/// # Errors
/// Returns a [`CiGap`] when the profile is disabled, disallowed, missing, or misconfigured.
pub fn run_derived_scenario_rounds(
    input: &RepeatedScenarioInput<'_>,
    baseline_mode: BaselineMode,
) -> Result<RepeatedScenarioOutcome, CiGap> {
    let name = input.check.profile.as_str();
    let label = match input.spec {
        Some(s) => format!("{}:invariant:{}", input.check.label(), s.name),
        None => input.check.label(),
    };
    let make_gap = |code: &str, detail: String| CiGap {
        report: format!("execution:{label}"),
        code: code.into(),
        detail,
    };
    let argv = input
        .execution
        .command(name, &input.check.params)
        .map_err(|e| make_gap("EXECUTION_REFUSED", e.to_string()))?;
    let profile = input
        .execution
        .profiles
        .get(name)
        .ok_or_else(|| make_gap("EXECUTION_REFUSED", "profile is not defined".into()))?;
    let format = profile.report.ok_or_else(|| {
        make_gap(
            "EXECUTION_REFUSED",
            "repeated runtime scenario requires a structured report format".into(),
        )
    })?;
    let static_plan = profile
        .typed_checks
        .as_ref()
        .and_then(TypedChecksProfile::static_plan);
    let effective_typed = input.typed_checks.or(static_plan.as_ref());
    if let Some(plan) = effective_typed {
        let policy = profile.typed_checks.as_ref().ok_or_else(|| {
            make_gap(
                "TYPED_CHECK_REFUSED",
                "profile has no typed_checks policy".into(),
            )
        })?;
        if let Err(errors) = validate_profile_and_plan(policy, plan) {
            return Err(make_gap("TYPED_CHECK_REFUSED", errors.join("; ")));
        }
    }

    let input_digest = canonical_sha256(&(
        name,
        &argv,
        &input.check.params,
        input.spec,
        effective_typed,
    ))
    .unwrap_or_else(|_| sha256(label.as_bytes()));
    let environment_digest = canonical_sha256(&(
        &profile.image,
        profile.memory_mb,
        profile.cpu_millis,
        profile.pids,
        profile.timeout_seconds,
        "isolated-docker",
        &profile.seed,
        &profile.typed_checks,
    ))
    .unwrap_or_else(|_| sha256(profile.image.as_bytes()));

    let recipe = load_profile_recipe(input.snapshot, profile, name, input.execution)
        .map_err(|(code, detail)| make_gap(code, detail))?;

    let ctx = RunContext {
        snapshot: input.snapshot,
        profile_name: name,
        profile,
        argv: &argv,
        label: &label,
        format,
        structured: true,
        input_digest,
        environment_digest,
        recipe,
        spec: input.spec,
        typed_checks: effective_typed,
        redactor: input.redactor,
        runner: input.runner,
        cancel: input.cancel,
    };

    let mut out = drive_rounds(&ctx, input.policy, input.expectations);
    if baseline_mode == BaselineMode::OptionalForNewOperation
        && out.sequence.run_state == RunBudgetState::Active
        && out
            .sequence
            .rounds
            .iter()
            .all(|r| r.side != SourceSide::Head)
    {
        append_head_confirmation_rounds(&ctx, input.policy, &mut out);
    }

    Ok(out)
}

fn append_head_confirmation_rounds(
    ctx: &RunContext<'_>,
    policy: &ComparisonPolicy,
    out: &mut RepeatedScenarioOutcome,
) {
    let target = policy.confirm_head_rounds.max(1);
    for round_num in 1..=target {
        if is_cancelled(ctx.cancel) {
            out.sequence.run_state = RunBudgetState::Cancelled;
            break;
        }

        let started = Instant::now();
        let res = ctx.run_and_import_round(SourceSide::Head, Some(round_num));
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        match res {
            Ok((ran, round_facts)) => {
                out.browser_artifacts.extend(ran.artifacts);
                let ev_id = round_facts.evidence_id();
                let outcome = match round_facts.runtime_observations.as_deref() {
                    Some(report) => RoundOutcome::Observed {
                        report: Box::new(report.clone()),
                        evidence_id: Some(ev_id),
                    },
                    None => RoundOutcome::ParseFailed {
                        detail: format!(
                            "HEAD round {round_num} produced no structured observations"
                        ),
                    },
                };
                out.facts.push(round_facts);
                out.sequence.rounds.push(RoundRecord {
                    side: SourceSide::Head,
                    round: round_num,
                    elapsed_ms,
                    outcome,
                });
            }
            Err(err) => {
                if cancelled_error(&err).is_some() {
                    out.sequence.run_state = RunBudgetState::Cancelled;
                    break;
                }

                let outcome = classify_side_error(&err, &mut out.gaps, ctx);
                out.sequence.rounds.push(RoundRecord {
                    side: SourceSide::Head,
                    round: round_num,
                    elapsed_ms,
                    outcome,
                });
                break;
            }
        }
    }
}

pub(super) fn drive_rounds(
    ctx: &RunContext<'_>,
    policy: &ComparisonPolicy,
    expectations: &[RuntimeExpectation],
) -> RepeatedScenarioOutcome {
    let mut rounds: Vec<RoundRecord> = Vec::new();
    let mut facts: Vec<CiFacts> = Vec::new();
    let mut browser_artifacts: Vec<CapturedArtifact> = Vec::new();
    let mut gaps: Vec<CiGap> = Vec::new();
    let (mut base_round, mut head_round) = (0u32, 0u32);
    let mut run_state = RunBudgetState::Active;

    let decision = loop {
        if is_cancelled(ctx.cancel) {
            run_state = RunBudgetState::Cancelled;
        }

        match decide_runtime_rounds(&rounds, expectations, policy, run_state) {
            DecisionStep::Final(decision) => break *decision,
            DecisionStep::RequestRound { side, .. } => {
                let round_num = match side {
                    SourceSide::DiffBase => {
                        base_round = base_round.saturating_add(1);
                        base_round
                    }
                    SourceSide::Head => {
                        head_round = head_round.saturating_add(1);
                        head_round
                    }
                    SourceSide::TargetTip => unreachable!("unexpected target_tip round"),
                };
                let started = Instant::now();
                let res = ctx.run_and_import_round(side, Some(round_num));
                let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

                if is_cancelled(ctx.cancel) {
                    run_state = RunBudgetState::Cancelled;
                    continue;
                }

                match res {
                    Ok((ran, round_facts)) => {
                        browser_artifacts.extend(ran.artifacts);
                        let ev_id = round_facts.evidence_id();
                        let outcome = match round_facts.runtime_observations.as_deref() {
                            Some(report) => RoundOutcome::Observed {
                                report: Box::new(report.clone()),
                                evidence_id: Some(ev_id),
                            },
                            None => RoundOutcome::ParseFailed {
                                detail: format!(
                                    "{side:?} round {round_num} produced no structured observations"
                                ),
                            },
                        };
                        facts.push(round_facts);
                        rounds.push(RoundRecord {
                            side,
                            round: round_num,
                            elapsed_ms,
                            outcome,
                        });
                    }
                    Err(err) => {
                        if let Some(cancelled) = cancelled_error(&err) {
                            let _ = cancelled;
                            run_state = RunBudgetState::Cancelled;
                            continue;
                        }

                        let outcome = classify_side_error(&err, &mut gaps, ctx);
                        rounds.push(RoundRecord {
                            side,
                            round: round_num,
                            elapsed_ms,
                            outcome,
                        });
                    }
                }
            }
        }
    };

    let sequence = SavedRoundSequence {
        schema_version: SchemaVersion,
        policy: policy.clone(),
        expectations: expectations.to_vec(),
        rounds,
        run_state,
    };
    RepeatedScenarioOutcome {
        decision,
        sequence,
        facts,
        browser_artifacts,
        gaps,
    }
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::SeqCst))
}

fn cancelled_error(err: &SideError) -> Option<&str> {
    match err {
        SideError::Execution(detail) if detail.starts_with(CANCELLED_PREFIX) => Some(detail),
        _ => None,
    }
}

fn classify_side_error(
    err: &SideError,
    gaps: &mut Vec<CiGap>,
    ctx: &RunContext<'_>,
) -> RoundOutcome {
    match err {
        SideError::Execution(detail) if detail.starts_with(RESET_FAILED_PREFIX) => {
            gaps.push(ctx.gap("EXECUTION_RESET_FAILED", detail.clone()));
            RoundOutcome::ResetFailed {
                detail: detail.clone(),
            }
        }
        SideError::Execution(detail) => {
            let code = classify_dispatch_gap(detail).map_or("EXECUTION_FAILED", |c| c.as_str());
            gaps.push(ctx.gap(code, detail.clone()));
            RoundOutcome::InfrastructureFailure {
                detail: detail.clone(),
            }
        }
        SideError::Parse(detail) => {
            gaps.push(ctx.gap("CI_REPORT_MALFORMED", detail.clone()));
            RoundOutcome::ParseFailed {
                detail: detail.clone(),
            }
        }
    }
}

fn load_profile_recipe(
    snapshot: &LocalSnapshot,
    profile: &ExecutionProfile,
    name: &str,
    execution: &Execution,
) -> Result<Option<EnvironmentRecipe>, (&'static str, String)> {
    let Some(recipe_name) = profile.environment_recipe.as_deref() else {
        return Ok(None);
    };
    load_approved_recipe(snapshot, recipe_name, name, execution)
        .map(Some)
        .map_err(|detail| {
            let code =
                classify_dispatch_gap(&detail).map_or("ENVIRONMENT_SETUP_FAILED", |c| c.as_str());
            (code, detail)
        })
}

/// Convenience helper checking whether `profile` opts into multi-round stability execution.
pub(super) fn uses_repeated_stability(profile: &ExecutionProfile, format: CiFormat) -> bool {
    let structured = profile.structured_observations || format == CiFormat::RuntimeObservation;
    structured && profile.compare_base && profile.stability.is_some()
}
