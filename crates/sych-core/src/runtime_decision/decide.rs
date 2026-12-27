//! Pure decision state machine for repeated runtime checks and offline sequence replay.

use std::mem;

use crate::runtime_obs::{
    CompareInput, DiffBounds, ObservationComparison, ObservationComparisonStatus,
    ObservationIdentity, compare_observations,
};
use crate::{EvidenceId, Redactor, SchemaVersion, SourceSide};

use super::eval::{ObservedRound, check_expectations, collect_and_mask};
use super::{
    ComparisonPolicy, DecisionStep, ExpectationViolation, InconclusiveReason, MaskedFieldAudit,
    RoundOutcome, RoundRecord, RunBudgetState, RuntimeDecision, RuntimeExpectation, RuntimeVerdict,
    SavedRoundSequence,
};

pub(super) struct RoundSummary {
    pub(super) base_attempts: u32,
    pub(super) head_attempts: u32,
    pub(super) total_elapsed_ms: u64,
    pub(super) evidence_ids: Vec<EvidenceId>,
    pub(super) base_identity: Option<ObservationIdentity>,
    pub(super) head_identity: Option<ObservationIdentity>,
    pub(super) compared_fields: Vec<String>,
    pub(super) masked_fields: Vec<MaskedFieldAudit>,
}

impl RoundSummary {
    fn decision(
        self,
        verdict: RuntimeVerdict,
        stopping_reason: String,
        violated_expectations: Vec<ExpectationViolation>,
        comparison: Option<ObservationComparison>,
    ) -> DecisionStep {
        DecisionStep::Final(Box::new(RuntimeDecision {
            schema_version: SchemaVersion,
            verdict,
            stopping_reason,
            base_attempts: self.base_attempts,
            head_attempts: self.head_attempts,
            total_elapsed_ms: self.total_elapsed_ms,
            compared_fields: self.compared_fields,
            violated_expectations,
            comparison,
            masked_fields: self.masked_fields,
            evidence_ids: self.evidence_ids,
            base_identity: self.base_identity,
            head_identity: self.head_identity,
        }))
    }
}

/// Pure, deterministic state machine over ordered runtime rounds for one scenario.
///
/// Requests the next round when bounded policy permits, or emits a terminal [`RuntimeDecision`].
/// Makes zero I/O, runner, scheduling, or model calls.
#[must_use]
pub fn decide_runtime_rounds(
    rounds: &[RoundRecord],
    expectations: &[RuntimeExpectation],
    policy: &ComparisonPolicy,
    run_state: RunBudgetState,
) -> DecisionStep {
    let mut summary = init_summary(rounds);

    if matches!(run_state, RunBudgetState::Cancelled) {
        return summary.decision(
            RuntimeVerdict::Inconclusive {
                reason: InconclusiveReason::Cancelled,
            },
            "run was cancelled; no further rounds started".into(),
            Vec::new(),
            None,
        );
    }

    if matches!(run_state, RunBudgetState::Superseded) {
        return summary.decision(
            RuntimeVerdict::Inconclusive {
                reason: InconclusiveReason::Superseded,
            },
            "run was superseded by a newer push; no further rounds started".into(),
            Vec::new(),
            None,
        );
    }

    if let Some((reason, detail)) = first_round_failure(rounds) {
        return summary.decision(
            RuntimeVerdict::Inconclusive { reason },
            detail,
            Vec::new(),
            None,
        );
    }

    let (base_obs, head_obs) = match collect_and_mask(rounds, expectations, policy, &mut summary) {
        Ok(pair) => pair,
        Err(detail) => {
            return summary.decision(
                RuntimeVerdict::Inconclusive {
                    reason: InconclusiveReason::IncompatibleEnvironment,
                },
                detail,
                Vec::new(),
                None,
            );
        }
    };

    if let Some(step) = evaluate_base_phase(&base_obs, policy, run_state, &mut summary) {
        return step;
    }

    evaluate_head_phase(
        &base_obs,
        &head_obs,
        expectations,
        policy,
        run_state,
        summary,
    )
}

/// Replays a saved round sequence offline with zero model or runner invocations, returning the
/// exact terminal [`RuntimeDecision`] (or `Inconclusive { MissingRounds }` if incomplete).
#[must_use]
pub fn replay_runtime_decision(saved: &SavedRoundSequence) -> RuntimeDecision {
    match decide_runtime_rounds(
        &saved.rounds,
        &saved.expectations,
        &saved.policy,
        saved.run_state,
    ) {
        DecisionStep::Final(decision) => *decision,
        DecisionStep::RequestRound { side, reason } => {
            let mut summary = init_summary(&saved.rounds);
            let _ = collect_and_mask(
                &saved.rounds,
                &saved.expectations,
                &saved.policy,
                &mut summary,
            );
            let DecisionStep::Final(decision) = summary.decision(
                RuntimeVerdict::Inconclusive {
                    reason: InconclusiveReason::MissingRounds,
                },
                format!("saved sequence missing required {side:?} round ({reason})"),
                Vec::new(),
                None,
            ) else {
                unreachable!("decision always returns Final");
            };
            *decision
        }
    }
}

fn init_summary(rounds: &[RoundRecord]) -> RoundSummary {
    let mut base_attempts = 0u32;
    let mut head_attempts = 0u32;
    let mut total_elapsed_ms = 0u64;
    let mut evidence_ids = Vec::new();
    for r in rounds {
        match r.side {
            SourceSide::DiffBase => base_attempts = base_attempts.saturating_add(1),
            SourceSide::Head => head_attempts = head_attempts.saturating_add(1),
            SourceSide::TargetTip => {}
        }
        total_elapsed_ms = total_elapsed_ms.saturating_add(r.elapsed_ms);
        if let RoundOutcome::Observed {
            evidence_id: Some(id),
            ..
        } = &r.outcome
            && !evidence_ids.contains(id)
        {
            evidence_ids.push(*id);
        }
    }
    evidence_ids.sort_unstable();
    RoundSummary {
        base_attempts,
        head_attempts,
        total_elapsed_ms,
        evidence_ids,
        base_identity: None,
        head_identity: None,
        compared_fields: Vec::new(),
        masked_fields: Vec::new(),
    }
}

fn first_round_failure(rounds: &[RoundRecord]) -> Option<(InconclusiveReason, String)> {
    for r in rounds {
        match &r.outcome {
            RoundOutcome::ResetFailed { detail } => {
                return Some((
                    InconclusiveReason::ResetFailed,
                    format!("{:?} round {} reset failed: {detail}", r.side, r.round),
                ));
            }
            RoundOutcome::InfrastructureFailure { detail } => {
                return Some((
                    InconclusiveReason::InfrastructureFailure,
                    format!(
                        "{:?} round {} infrastructure failure: {detail}",
                        r.side, r.round
                    ),
                ));
            }
            RoundOutcome::ParseFailed { detail } => {
                return Some((
                    InconclusiveReason::ParseFailed,
                    format!("{:?} round {} parse failed: {detail}", r.side, r.round),
                ));
            }
            RoundOutcome::Observed { .. } => {}
        }
    }
    None
}

fn budget_stop(
    policy: &ComparisonPolicy,
    run_state: RunBudgetState,
    total_elapsed_ms: u64,
) -> Option<(InconclusiveReason, String)> {
    if total_elapsed_ms >= policy.max_total_elapsed_ms {
        return Some((
            InconclusiveReason::TimeLimitReached,
            format!(
                "elapsed time ({total_elapsed_ms} ms) reached policy limit ({} ms)",
                policy.max_total_elapsed_ms
            ),
        ));
    }

    if run_state == RunBudgetState::BudgetExhausted {
        return Some((
            InconclusiveReason::BudgetExhausted,
            "run execution budget exhausted before stability could be established".into(),
        ));
    }

    None
}

fn all_rounds_agree(rounds: &[ObservedRound]) -> bool {
    let Some(first) = rounds.first() else {
        return true;
    };
    rounds
        .iter()
        .skip(1)
        .all(|r| r.masked_report.observations == first.masked_report.observations)
}

fn evaluate_base_phase(
    base_obs: &[ObservedRound],
    policy: &ComparisonPolicy,
    run_state: RunBudgetState,
    summary: &mut RoundSummary,
) -> Option<DecisionStep> {
    let base_count = u32::try_from(base_obs.len()).unwrap_or(u32::MAX);
    if base_count < policy.initial_base_rounds {
        if let Some((reason, detail)) = budget_stop(policy, run_state, summary.total_elapsed_ms) {
            return Some(take_summary(summary).decision(
                RuntimeVerdict::Inconclusive { reason },
                detail,
                Vec::new(),
                None,
            ));
        }

        return Some(DecisionStep::RequestRound {
            side: SourceSide::DiffBase,
            reason: format!(
                "collect initial baseline round {}/{}",
                base_count + 1,
                policy.initial_base_rounds
            ),
        });
    }

    if !all_rounds_agree(base_obs) {
        if base_count < policy.max_rounds_per_side
            && budget_stop(policy, run_state, summary.total_elapsed_ms).is_none()
        {
            return Some(DecisionStep::RequestRound {
                side: SourceSide::DiffBase,
                reason: format!(
                    "baseline rounds disagreed; bounded retry {}/{}",
                    base_count + 1,
                    policy.max_rounds_per_side
                ),
            });
        }

        return Some(take_summary(summary).decision(
            RuntimeVerdict::FlakyBase,
            format!(
                "baseline rounds disagreed across {base_count} attempts (max {} per side)",
                policy.max_rounds_per_side
            ),
            Vec::new(),
            None,
        ));
    }

    None
}

fn evaluate_head_phase(
    base_obs: &[ObservedRound],
    head_obs: &[ObservedRound],
    expectations: &[RuntimeExpectation],
    policy: &ComparisonPolicy,
    run_state: RunBudgetState,
    summary: RoundSummary,
) -> DecisionStep {
    let head_count = u32::try_from(head_obs.len()).unwrap_or(u32::MAX);
    if head_count < policy.initial_head_rounds {
        if let Some((reason, detail)) = budget_stop(policy, run_state, summary.total_elapsed_ms) {
            return summary.decision(
                RuntimeVerdict::Inconclusive { reason },
                detail,
                Vec::new(),
                None,
            );
        }

        return DecisionStep::RequestRound {
            side: SourceSide::Head,
            reason: format!(
                "collect initial head round {}/{}",
                head_count + 1,
                policy.initial_head_rounds
            ),
        };
    }

    let base_rep = &base_obs[0];
    let head_first = &head_obs[0];
    let comparison = compare_observations(&CompareInput {
        base: Some(&base_rep.masked_report),
        head: Some(&head_first.masked_report),
        base_evidence_id: base_rep.evidence_id,
        head_evidence_id: head_first.evidence_id,
        extra_gaps: &[],
        bounds: &DiffBounds::default(),
        redactor: Redactor::builtin(),
    });
    if comparison.status == ObservationComparisonStatus::Incomplete {
        return summary.decision(
            RuntimeVerdict::Inconclusive {
                reason: InconclusiveReason::ComparisonGap,
            },
            format!(
                "observation comparison incomplete with {} gap(s)",
                comparison.gaps.len()
            ),
            Vec::new(),
            Some(comparison),
        );
    }

    let base_violations = check_expectations(&base_rep.masked_report, expectations);
    let first_head_violations = check_expectations(&head_first.masked_report, expectations);

    // Fast path: head matches stable base with identical expectation outcomes on initial round.
    if head_count == policy.initial_head_rounds
        && comparison.status == ObservationComparisonStatus::Identical
        && base_violations == first_head_violations
    {
        return if first_head_violations.is_empty() {
            summary.decision(
                RuntimeVerdict::StableEqual,
                "stable baseline and initial head round matched with all expectations satisfied"
                    .into(),
                Vec::new(),
                Some(comparison),
            )
        } else {
            summary.decision(
                RuntimeVerdict::PreExistingFailure,
                "explicit expectation failed identically on stable baseline and head".into(),
                first_head_violations,
                Some(comparison),
            )
        };
    }

    confirm_or_classify_head(
        head_obs,
        &base_violations,
        first_head_violations,
        comparison,
        policy,
        run_state,
        summary,
    )
}

fn confirm_or_classify_head(
    head_obs: &[ObservedRound],
    base_violations: &[ExpectationViolation],
    first_head_violations: Vec<ExpectationViolation>,
    comparison: ObservationComparison,
    policy: &ComparisonPolicy,
    run_state: RunBudgetState,
    summary: RoundSummary,
) -> DecisionStep {
    let head_count = u32::try_from(head_obs.len()).unwrap_or(u32::MAX);
    if head_count < policy.confirm_head_rounds {
        if let Some((reason, detail)) = budget_stop(policy, run_state, summary.total_elapsed_ms) {
            return summary.decision(
                RuntimeVerdict::Inconclusive { reason },
                detail,
                first_head_violations,
                Some(comparison),
            );
        }

        return DecisionStep::RequestRound {
            side: SourceSide::Head,
            reason: format!(
                "confirm observed head difference on fresh round {}/{}",
                head_count + 1,
                policy.confirm_head_rounds
            ),
        };
    }

    if !all_rounds_agree(head_obs) {
        if head_count < policy.max_rounds_per_side
            && budget_stop(policy, run_state, summary.total_elapsed_ms).is_none()
        {
            return DecisionStep::RequestRound {
                side: SourceSide::Head,
                reason: format!(
                    "head rounds conflicted; bounded retry {}/{}",
                    head_count + 1,
                    policy.max_rounds_per_side
                ),
            };
        }

        return summary.decision(
            RuntimeVerdict::FlakyHead,
            format!(
                "head rounds conflicted across {head_count} attempts (max {} per side)",
                policy.max_rounds_per_side
            ),
            first_head_violations,
            Some(comparison),
        );
    }

    classify_stable_pair(base_violations, first_head_violations, comparison, summary)
}

fn classify_stable_pair(
    base_violations: &[ExpectationViolation],
    head_violations: Vec<ExpectationViolation>,
    comparison: ObservationComparison,
    summary: RoundSummary,
) -> DecisionStep {
    // Field-scoped check: any expectation that passed on stable DIFF_BASE and failed on stable
    // HEAD is a ConfirmedRegression even if another unrelated expectation failed on DIFF_BASE.
    let newly_violated: Vec<ExpectationViolation> = head_violations
        .iter()
        .filter(|hv| {
            !base_violations.iter().any(|bv| {
                bv.observation_id == hv.observation_id && bv.description == hv.description
            })
        })
        .cloned()
        .collect();
    if !newly_violated.is_empty() {
        return summary.decision(
            RuntimeVerdict::ConfirmedRegression,
            format!(
                "stable passing baseline vs reproducibly failing head ({} newly violated expectation(s))",
                newly_violated.len()
            ),
            newly_violated,
            Some(comparison),
        );
    }

    if !base_violations.is_empty() && !head_violations.is_empty() {
        return summary.decision(
            RuntimeVerdict::PreExistingFailure,
            "explicit expectation already failed on the stable baseline".into(),
            head_violations,
            Some(comparison),
        );
    }

    if comparison.status == ObservationComparisonStatus::Changed {
        return summary.decision(
            RuntimeVerdict::StableChangeNoRegression,
            "reproducible difference observed between baseline and head with no violated \
             expectation"
                .into(),
            Vec::new(),
            Some(comparison),
        );
    }

    summary.decision(
        RuntimeVerdict::StableEqual,
        "reproducible baseline and head rounds matched with all expectations satisfied".into(),
        Vec::new(),
        Some(comparison),
    )
}

fn take_summary(summary: &mut RoundSummary) -> RoundSummary {
    RoundSummary {
        base_attempts: summary.base_attempts,
        head_attempts: summary.head_attempts,
        total_elapsed_ms: summary.total_elapsed_ms,
        evidence_ids: mem::take(&mut summary.evidence_ids),
        base_identity: summary.base_identity.take(),
        head_identity: summary.head_identity.take(),
        compared_fields: mem::take(&mut summary.compared_fields),
        masked_fields: mem::take(&mut summary.masked_fields),
    }
}
