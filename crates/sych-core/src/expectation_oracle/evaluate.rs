//! Pure field-scoped and missing-baseline evaluator for `#370` derived requirement scenarios.
//!
//! Guarantees:
//! 1. Every expectation is evaluated independently by field and [`ExpectationRole`].
//! 2. A stated change on field A (`TaskRequirement`) NEVER excuses an unintended regression on
//!    an unrelated field B (`RegressionInvariant` passing on `DIFF_BASE` and breaking on `HEAD`).
//! 3. Brand-new operations with `BaselineMode::OptionalForNewOperation` missing on `DIFF_BASE`
//!    yield `RequirementSatisfiedNoBaseline` or `RequirementViolatedNoBaseline` after stable
//!    `HEAD` confirmation — NEVER falsely claiming `ConfirmedRegression`.

use crate::runtime_decision::{
    ComparisonPolicy, ExpectationViolation, RoundOutcome, RoundRecord, RunBudgetState,
    RuntimeExpectation,
};
use crate::runtime_obs::RuntimeObservationReport;
use crate::{EvidenceId, Sha256Digest, SourceSide};

use super::{
    BaselineMode, DerivedRequirementScenario, ExpectationRole, FieldExpectationOutcome,
    RequirementRuntimeOutcome, RequirementRuntimeVerdict, TaggedExpectation,
};

/// Evaluates one [`RuntimeExpectation`] against a single [`RuntimeObservationReport`].
pub fn evaluate_single_expectation(
    report: &RuntimeObservationReport,
    exp: &RuntimeExpectation,
) -> Result<(), ExpectationViolation> {
    match exp {
        RuntimeExpectation::ScalarEquals {
            observation_id,
            field,
            expected,
        } => {
            let actual = report
                .observations
                .iter()
                .find(|o| o.id == *observation_id)
                .and_then(|o| o.scalars.get(field));
            if actual == Some(expected) {
                Ok(())
            } else {
                Err(ExpectationViolation {
                    observation_id: observation_id.clone(),
                    description: format!("scalar `{field}` must equal {expected}"),
                    actual: actual.map_or_else(|| "missing".into(), ToString::to_string),
                })
            }
        }
        RuntimeExpectation::EventsEqual {
            observation_id,
            expected,
        } => {
            let actual = report
                .observations
                .iter()
                .find(|o| o.id == *observation_id)
                .map(|o| &o.events);
            if actual == Some(expected) {
                Ok(())
            } else {
                Err(ExpectationViolation {
                    observation_id: observation_id.clone(),
                    description: format!("events must equal {} expected item(s)", expected.len()),
                    actual: actual.map_or_else(
                        || "missing observation".into(),
                        |evs| {
                            evs.iter()
                                .map(|e| e.name.as_str())
                                .collect::<Vec<_>>()
                                .join(" -> ")
                        },
                    ),
                })
            }
        }
        RuntimeExpectation::EventCountEquals {
            observation_id,
            event_name,
            expected_count,
        } => {
            let actual = report
                .observations
                .iter()
                .find(|o| o.id == *observation_id)
                .map(|o| {
                    u32::try_from(o.events.iter().filter(|e| e.name == *event_name).count())
                        .unwrap_or(u32::MAX)
                });
            if actual == Some(*expected_count) {
                Ok(())
            } else {
                Err(ExpectationViolation {
                    observation_id: observation_id.clone(),
                    description: format!("event `{event_name}` count must equal {expected_count}"),
                    actual: actual.map_or_else(|| "missing".into(), |c| c.to_string()),
                })
            }
        }
        RuntimeExpectation::ExitCodeEquals {
            observation_id,
            expected,
        } => {
            let actual = report
                .observations
                .iter()
                .find(|o| o.id == *observation_id)
                .and_then(|o| o.exit_code);
            if actual == Some(*expected) {
                Ok(())
            } else {
                Err(ExpectationViolation {
                    observation_id: observation_id.clone(),
                    description: format!("exit_code must equal {expected}"),
                    actual: actual.map_or_else(|| "missing".into(), |c| c.to_string()),
                })
            }
        }
    }
}

/// Evaluates `scenario` against its collected `DIFF_BASE` and `HEAD` runtime rounds using
/// field-scoped classification and optional missing-baseline handling.
#[must_use]
pub fn evaluate_derived_scenario(
    scenario: &DerivedRequirementScenario,
    rounds: &[RoundRecord],
    policy: &ComparisonPolicy,
    run_state: RunBudgetState,
    cache_digest: &Sha256Digest,
) -> RequirementRuntimeOutcome {
    let evidence_ids = collect_evidence_ids(rounds);
    let make_outcome = |verdict, detail, field_outcomes, gap_code| RequirementRuntimeOutcome {
        verdict,
        detail,
        cache_digest: Some(cache_digest.clone()),
        supporting_excerpt: Some(scenario.supporting_excerpt.clone()),
        field_outcomes,
        evidence_ids: evidence_ids.clone(),
        gap_code,
    };

    if matches!(
        run_state,
        RunBudgetState::BudgetExhausted | RunBudgetState::Cancelled | RunBudgetState::Superseded
    ) {
        let code = format!("{run_state:?}").to_ascii_uppercase();
        return make_outcome(
            RequirementRuntimeVerdict::Inconclusive,
            format!("derived expectation check stopped: {code}"),
            Vec::new(),
            Some(code),
        );
    }

    let base_reports = side_reports(rounds, SourceSide::DiffBase);
    let head_reports = side_reports(rounds, SourceSide::Head);
    let base_failed = side_has_failure(rounds, SourceSide::DiffBase);
    let head_failed = side_has_failure(rounds, SourceSide::Head);

    if head_failed || head_reports.is_empty() {
        return make_outcome(
            RequirementRuntimeVerdict::Inconclusive,
            "HEAD runtime rounds failed or produced no observations".into(),
            Vec::new(),
            Some("HEAD_EXECUTION_FAILED".into()),
        );
    }

    if !reports_agree(&head_reports) {
        return make_outcome(
            RequirementRuntimeVerdict::FlakyHead,
            format!(
                "HEAD observations conflicted across {} round(s)",
                head_reports.len()
            ),
            Vec::new(),
            Some("FLAKY_HEAD".into()),
        );
    }

    let head_rep = head_reports[0];

    // Missing/unavailable baseline path for brand-new operations (`OptionalForNewOperation`).
    if base_reports.is_empty() || base_failed {
        if scenario.baseline_mode == BaselineMode::OptionalForNewOperation {
            let required_head = usize::try_from(policy.confirm_head_rounds).unwrap_or(2);
            if head_reports.len() < required_head {
                return make_outcome(
                    RequirementRuntimeVerdict::Inconclusive,
                    format!(
                        "new operation missing DIFF_BASE requires {required_head} agreeing HEAD rounds (got {})",
                        head_reports.len()
                    ),
                    Vec::new(),
                    Some("INSUFFICIENT_HEAD_ROUNDS".into()),
                );
            }

            return classify_no_baseline(scenario, head_rep, cache_digest, evidence_ids);
        }

        return make_outcome(
            RequirementRuntimeVerdict::Inconclusive,
            "DIFF_BASE baseline rounds were unavailable for a baseline-required scenario".into(),
            Vec::new(),
            Some("BASE_UNAVAILABLE".into()),
        );
    }

    if !reports_agree(&base_reports) {
        return make_outcome(
            RequirementRuntimeVerdict::FlakyBase,
            format!(
                "DIFF_BASE observations conflicted across {} round(s)",
                base_reports.len()
            ),
            Vec::new(),
            Some("FLAKY_BASE".into()),
        );
    }

    classify_paired(
        scenario,
        base_reports[0],
        head_rep,
        cache_digest,
        evidence_ids,
    )
}

fn classify_no_baseline(
    scenario: &DerivedRequirementScenario,
    head_rep: &RuntimeObservationReport,
    cache_digest: &Sha256Digest,
    evidence_ids: Vec<EvidenceId>,
) -> RequirementRuntimeOutcome {
    let mut field_outcomes = Vec::with_capacity(scenario.expectations.len());
    let mut any_violated = false;

    for tagged in &scenario.expectations {
        let (head_passed, verdict, detail) = match evaluate_single_expectation(
            head_rep,
            &tagged.expectation,
        ) {
            Ok(()) => (
                true,
                RequirementRuntimeVerdict::RequirementSatisfiedNoBaseline,
                format!(
                    "`{}` satisfied on stable HEAD (no DIFF_BASE baseline)",
                    tagged.field_label
                ),
            ),
            Err(v) => {
                any_violated = true;
                (
                    false,
                    RequirementRuntimeVerdict::RequirementViolatedNoBaseline,
                    format!(
                        "`{}` violated on stable HEAD without DIFF_BASE baseline: {} (actual: {})",
                        tagged.field_label, v.description, v.actual
                    ),
                )
            }
        };
        field_outcomes.push(FieldExpectationOutcome {
            expectation_id: tagged.expectation_id.clone(),
            observation_id: obs_id_of(tagged).to_owned(),
            field_label: tagged.field_label.clone(),
            role: tagged.role,
            base_passed: None,
            head_passed,
            verdict,
            detail,
        });
    }

    let (verdict, detail) = if any_violated {
        (
            RequirementRuntimeVerdict::RequirementViolatedNoBaseline,
            format!(
                "stable HEAD violated requirement `{}` ({}) without a DIFF_BASE baseline (not claimed as a base-vs-head regression)",
                scenario.criterion_id,
                scenario.source_lines.display()
            ),
        )
    } else {
        (
            RequirementRuntimeVerdict::RequirementSatisfiedNoBaseline,
            format!(
                "stable HEAD satisfied requirement `{}` ({}) for new operation without a DIFF_BASE baseline",
                scenario.criterion_id,
                scenario.source_lines.display()
            ),
        )
    };

    RequirementRuntimeOutcome {
        verdict,
        detail,
        cache_digest: Some(cache_digest.clone()),
        supporting_excerpt: Some(scenario.supporting_excerpt.clone()),
        field_outcomes,
        evidence_ids,
        gap_code: Some("NO_BASELINE_NEW_OPERATION".into()),
    }
}

fn classify_paired(
    scenario: &DerivedRequirementScenario,
    base_report: &RuntimeObservationReport,
    head_report: &RuntimeObservationReport,
    cache_digest: &Sha256Digest,
    evidence_ids: Vec<EvidenceId>,
) -> RequirementRuntimeOutcome {
    let field_outcomes: Vec<FieldExpectationOutcome> = scenario
        .expectations
        .iter()
        .map(|tagged| evaluate_paired_field(scenario, tagged, base_report, head_report))
        .collect();

    let has_regression = field_outcomes
        .iter()
        .any(|f| f.verdict == RequirementRuntimeVerdict::ConfirmedRegression);
    let has_mismatch = field_outcomes
        .iter()
        .any(|f| f.verdict == RequirementRuntimeVerdict::RequirementMismatch);
    let has_pre_existing = field_outcomes
        .iter()
        .any(|f| f.verdict == RequirementRuntimeVerdict::PreExistingFailure);

    let (verdict, detail) = if has_regression {
        (
            RequirementRuntimeVerdict::ConfirmedRegression,
            format!(
                "unrelated invariant regressed on HEAD despite stated requirement `{}` ({})",
                scenario.criterion_id,
                scenario.source_lines.display()
            ),
        )
    } else if has_mismatch {
        (
            RequirementRuntimeVerdict::RequirementMismatch,
            format!(
                "stable HEAD violated derived requirement `{}` ({})",
                scenario.criterion_id,
                scenario.source_lines.display()
            ),
        )
    } else if has_pre_existing {
        (
            RequirementRuntimeVerdict::PreExistingFailure,
            "invariant already failed identically on DIFF_BASE and HEAD".into(),
        )
    } else {
        (
            RequirementRuntimeVerdict::IntendedChangeMatched,
            format!(
                "stable HEAD satisfied all derived expectations for `{}` ({})",
                scenario.criterion_id,
                scenario.source_lines.display()
            ),
        )
    };

    RequirementRuntimeOutcome {
        verdict,
        detail,
        cache_digest: Some(cache_digest.clone()),
        supporting_excerpt: Some(scenario.supporting_excerpt.clone()),
        field_outcomes,
        evidence_ids,
        gap_code: None,
    }
}

fn evaluate_paired_field(
    scenario: &DerivedRequirementScenario,
    tagged: &TaggedExpectation,
    base_report: &RuntimeObservationReport,
    head_report: &RuntimeObservationReport,
) -> FieldExpectationOutcome {
    let base_passed = evaluate_single_expectation(base_report, &tagged.expectation).is_ok();
    let head_check = evaluate_single_expectation(head_report, &tagged.expectation);
    let head_passed = head_check.is_ok();

    let (verdict, detail) = match (tagged.role, base_passed, head_check) {
        (ExpectationRole::RegressionInvariant, true, Err(v)) => (
            RequirementRuntimeVerdict::ConfirmedRegression,
            format!(
                "unrelated field `{}` passed on DIFF_BASE and regressed on HEAD: {} (actual: {})",
                tagged.field_label, v.description, v.actual
            ),
        ),
        (ExpectationRole::RegressionInvariant, false, Err(v)) => (
            RequirementRuntimeVerdict::PreExistingFailure,
            format!(
                "invariant `{}` already failed on DIFF_BASE and HEAD: {} (actual: {})",
                tagged.field_label, v.description, v.actual
            ),
        ),
        (ExpectationRole::TaskRequirement, _, Err(v)) => (
            RequirementRuntimeVerdict::RequirementMismatch,
            format!(
                "requirement `{}` ({}) failed on HEAD for `{}`: {} (actual: {})",
                scenario.criterion_id,
                scenario.source_lines.display(),
                tagged.field_label,
                v.description,
                v.actual
            ),
        ),
        (_, _, Ok(())) => (
            RequirementRuntimeVerdict::IntendedChangeMatched,
            format!("`{}` satisfied on stable HEAD", tagged.field_label),
        ),
    };

    FieldExpectationOutcome {
        expectation_id: tagged.expectation_id.clone(),
        observation_id: obs_id_of(tagged).to_owned(),
        field_label: tagged.field_label.clone(),
        role: tagged.role,
        base_passed: Some(base_passed),
        head_passed,
        verdict,
        detail,
    }
}

fn obs_id_of(tagged: &TaggedExpectation) -> &str {
    match &tagged.expectation {
        RuntimeExpectation::ScalarEquals { observation_id, .. }
        | RuntimeExpectation::EventsEqual { observation_id, .. }
        | RuntimeExpectation::EventCountEquals { observation_id, .. }
        | RuntimeExpectation::ExitCodeEquals { observation_id, .. } => observation_id.as_str(),
    }
}

fn side_reports(rounds: &[RoundRecord], side: SourceSide) -> Vec<&RuntimeObservationReport> {
    rounds
        .iter()
        .filter(|r| r.side == side)
        .filter_map(|r| match &r.outcome {
            RoundOutcome::Observed { report, .. } => Some(report.as_ref()),
            _ => None,
        })
        .collect()
}

fn side_has_failure(rounds: &[RoundRecord], side: SourceSide) -> bool {
    rounds
        .iter()
        .any(|r| r.side == side && !matches!(r.outcome, RoundOutcome::Observed { .. }))
}

fn reports_agree(reports: &[&RuntimeObservationReport]) -> bool {
    let Some(first) = reports.first() else {
        return false;
    };
    reports
        .iter()
        .skip(1)
        .all(|r| r.observations == first.observations)
}

fn collect_evidence_ids(rounds: &[RoundRecord]) -> Vec<EvidenceId> {
    let mut ids = Vec::new();
    for r in rounds {
        if let RoundOutcome::Observed {
            evidence_id: Some(id),
            ..
        } = r.outcome
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids
}
