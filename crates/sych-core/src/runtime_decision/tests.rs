use std::collections::BTreeMap;

use uuid::Uuid;

use crate::runtime_obs::{
    ObservationIdentity, ObservedEvent, RuntimeObservationReport, ScalarValue, ScenarioObservation,
};
use crate::{EvidenceId, GitHashAlgorithm, GitObjectId, SchemaVersion, SourceSide, sha256};

use super::*;

fn oid(ch: char) -> GitObjectId {
    GitObjectId::new(GitHashAlgorithm::Sha1, &ch.to_string().repeat(40)).expect("oid")
}

fn mk_round(
    side: SourceSide,
    round: u32,
    total: i64,
    timestamp: Option<&str>,
    ev_num: u128,
) -> RoundRecord {
    let mut scalars = BTreeMap::from([("order_total".into(), ScalarValue::Integer(total))]);
    if let Some(ts) = timestamp {
        scalars.insert("timestamp".into(), ScalarValue::Text(ts.into()));
    }

    let commit_oid = match side {
        SourceSide::DiffBase => oid('1'),
        SourceSide::Head => oid('2'),
        SourceSide::TargetTip => oid('3'),
    };
    RoundRecord {
        side,
        round,
        elapsed_ms: 50,
        outcome: RoundOutcome::Observed {
            report: Box::new(RuntimeObservationReport {
                schema_version: SchemaVersion,
                identity: ObservationIdentity {
                    commit_oid,
                    side,
                    scenario_id: "checkout".into(),
                    input_digest: sha256(b"input-v1"),
                    profile_name: "checkout-obs".into(),
                    runner_image_digest: "alpine:3.20@sha256:0000000000000000000000000000000000000000000000000000000000000000".into(),
                    environment_digest: sha256(b"env-v1"),
                    seed: Some("seed-1".into()),
                },
                observations: vec![ScenarioObservation {
                    id: "order-1".into(),
                    scalars,
                    events: vec![ObservedEvent {
                        name: "order_created".into(),
                        attributes: BTreeMap::new(),
                    }],
                    exit_code: Some(0),
                    truncated: false,
                    truncation_notes: Vec::new(),
                }],
                artifacts: Vec::new(),
                truncated: false,
                truncation_notes: Vec::new(),
            }),
            evidence_id: Some(EvidenceId(Uuid::from_u128(ev_num))),
        },
    }
}

fn drive(
    mut base_vals: Vec<i64>,
    mut head_vals: Vec<i64>,
    expectations: &[RuntimeExpectation],
    policy: &ComparisonPolicy,
) -> (RuntimeDecision, Vec<RoundRecord>) {
    let mut rounds = Vec::new();
    let (mut b_idx, mut h_idx, mut ev) = (0u32, 0u32, 1u128);
    loop {
        match decide_runtime_rounds(&rounds, expectations, policy, RunBudgetState::Active) {
            DecisionStep::Final(d) => return (*d, rounds),
            DecisionStep::RequestRound { side, .. } => {
                let (val, rnum) = match side {
                    SourceSide::DiffBase => {
                        b_idx += 1;
                        let v = if base_vals.is_empty() {
                            900
                        } else {
                            base_vals.remove(0)
                        };
                        (v, b_idx)
                    }
                    SourceSide::Head => {
                        h_idx += 1;
                        let v = if head_vals.is_empty() {
                            900
                        } else {
                            head_vals.remove(0)
                        };
                        (v, h_idx)
                    }
                    SourceSide::TargetTip => unreachable!(),
                };
                rounds.push(mk_round(side, rnum, val, None, ev));
                ev += 1;
            }
        }
    }
}

#[test]
fn table_driven_core_four_cases_confirm_regression_only_on_passing_base_and_failing_head() {
    struct Case<'a> {
        name: &'a str,
        base: Vec<i64>,
        head: Vec<i64>,
        expectations: Vec<RuntimeExpectation>,
        want: RuntimeVerdict,
        want_base: u32,
        want_head: u32,
    }

    let policy = ComparisonPolicy::default();
    let assert_900 = vec![RuntimeExpectation::ScalarEquals {
        observation_id: "order-1".into(),
        field: "order_total".into(),
        expected: ScalarValue::Integer(900),
    }];

    let cases = [
        Case {
            name: "stable equality",
            base: vec![900, 900],
            head: vec![900],
            expectations: assert_900.clone(),
            want: RuntimeVerdict::StableEqual,
            want_base: 2,
            want_head: 1,
        },
        Case {
            name: "stable change without assertion",
            base: vec![900, 900],
            head: vec![1000, 1000],
            expectations: Vec::new(),
            want: RuntimeVerdict::StableChangeNoRegression,
            want_base: 2,
            want_head: 2,
        },
        Case {
            name: "passing base with repeated head failure",
            base: vec![900, 900],
            head: vec![1000, 1000],
            expectations: assert_900.clone(),
            want: RuntimeVerdict::ConfirmedRegression,
            want_base: 2,
            want_head: 2,
        },
        Case {
            name: "same failure on both sides (pre-existing)",
            base: vec![1000, 1000],
            head: vec![1000],
            expectations: assert_900,
            want: RuntimeVerdict::PreExistingFailure,
            want_base: 2,
            want_head: 1,
        },
    ];

    for c in cases {
        let (decision, rounds) = drive(c.base, c.head, &c.expectations, &policy);
        assert_eq!(decision.verdict, c.want, "case `{}`", c.name);
        assert_eq!(decision.base_attempts, c.want_base, "case `{}`", c.name);
        assert_eq!(decision.head_attempts, c.want_head, "case `{}`", c.name);
        assert_eq!(
            decision.verdict == RuntimeVerdict::ConfirmedRegression,
            c.name == "passing base with repeated head failure"
        );

        let saved = SavedRoundSequence {
            schema_version: SchemaVersion,
            policy: policy.clone(),
            expectations: c.expectations,
            rounds,
            run_state: RunBudgetState::Active,
        };
        assert_eq!(
            replay_runtime_decision(&saved),
            decision,
            "offline replay must reproduce exact decision and evidence ids for `{}`",
            c.name
        );
    }
}

#[test]
fn volatile_timestamp_is_masked_with_audit_while_decisive_fields_refuse_masking() {
    let policy = ComparisonPolicy {
        eligible_volatile_fields: vec!["timestamp".into(), "order_total".into()],
        ..ComparisonPolicy::default()
    };
    let assert_900 = vec![RuntimeExpectation::ScalarEquals {
        observation_id: "order-1".into(),
        field: "order_total".into(),
        expected: ScalarValue::Integer(900),
    }];
    let rounds = vec![
        mk_round(
            SourceSide::DiffBase,
            1,
            900,
            Some("2026-01-01T00:00:01Z"),
            1,
        ),
        mk_round(
            SourceSide::DiffBase,
            2,
            900,
            Some("2026-01-01T00:00:02Z"),
            2,
        ),
        mk_round(SourceSide::Head, 1, 900, Some("2026-01-01T00:00:03Z"), 3),
    ];
    let DecisionStep::Final(d) =
        decide_runtime_rounds(&rounds, &assert_900, &policy, RunBudgetState::Active)
    else {
        panic!("expected final decision");
    };
    assert_eq!(d.verdict, RuntimeVerdict::StableEqual);
    assert!(
        d.masked_fields
            .iter()
            .any(|m| m.field == "timestamp" && m.masked),
        "{:?}",
        d.masked_fields
    );
    assert!(
        d.masked_fields
            .iter()
            .any(|m| m.field == "order_total" && !m.masked && m.reason.contains("MASK_REFUSED")),
        "decisive field must never be masked: {:?}",
        d.masked_fields
    );
}

#[test]
fn unstable_base_and_conflicting_head_trigger_bounded_retries_and_never_false_pass() {
    let policy = ComparisonPolicy::default();
    let assert_900 = vec![RuntimeExpectation::ScalarEquals {
        observation_id: "order-1".into(),
        field: "order_total".into(),
        expected: ScalarValue::Integer(900),
    }];

    let (flaky_base, _) = drive(vec![900, 901, 900, 901], vec![], &assert_900, &policy);
    assert_eq!(flaky_base.verdict, RuntimeVerdict::FlakyBase);
    assert_eq!(flaky_base.base_attempts, 4);
    assert_eq!(flaky_base.head_attempts, 0);

    let (flaky_head, _) = drive(
        vec![900, 900],
        vec![1000, 900, 1000, 900],
        &assert_900,
        &policy,
    );
    assert_eq!(flaky_head.verdict, RuntimeVerdict::FlakyHead);
    assert_eq!(flaky_head.base_attempts, 2);
    assert_eq!(flaky_head.head_attempts, 4);
}

#[test]
fn explicit_reasons_cover_all_inconclusive_modes_and_cancel_stops_immediately() {
    let policy = ComparisonPolicy::default();

    // Missing rounds on offline replay.
    let saved_missing = SavedRoundSequence {
        schema_version: SchemaVersion,
        policy: policy.clone(),
        expectations: Vec::new(),
        rounds: vec![mk_round(SourceSide::DiffBase, 1, 900, None, 1)],
        run_state: RunBudgetState::Active,
    };
    assert_eq!(
        replay_runtime_decision(&saved_missing).verdict,
        RuntimeVerdict::Inconclusive {
            reason: InconclusiveReason::MissingRounds
        }
    );

    // Reset failure, infra failure, parse failure.
    for (outcome, want) in [
        (
            RoundOutcome::ResetFailed {
                detail: "dirty seed".into(),
            },
            InconclusiveReason::ResetFailed,
        ),
        (
            RoundOutcome::InfrastructureFailure {
                detail: "daemon down".into(),
            },
            InconclusiveReason::InfrastructureFailure,
        ),
        (
            RoundOutcome::ParseFailed {
                detail: "bad json".into(),
            },
            InconclusiveReason::ParseFailed,
        ),
    ] {
        let rounds = vec![RoundRecord {
            side: SourceSide::DiffBase,
            round: 1,
            elapsed_ms: 10,
            outcome,
        }];
        let DecisionStep::Final(d) =
            decide_runtime_rounds(&rounds, &[], &policy, RunBudgetState::Active)
        else {
            panic!("expected final inconclusive");
        };
        assert_eq!(d.verdict, RuntimeVerdict::Inconclusive { reason: want });
    }

    // Incompatible environment digest across rounds.
    let r1 = mk_round(SourceSide::DiffBase, 1, 900, None, 1);
    let mut r2 = mk_round(SourceSide::DiffBase, 2, 900, None, 2);
    if let RoundOutcome::Observed { report, .. } = &mut r2.outcome {
        report.identity.environment_digest = sha256(b"env-v2");
    }

    let DecisionStep::Final(env_d) =
        decide_runtime_rounds(&[r1, r2], &[], &policy, RunBudgetState::Active)
    else {
        panic!("expected incompatible environment");
    };
    assert_eq!(
        env_d.verdict,
        RuntimeVerdict::Inconclusive {
            reason: InconclusiveReason::IncompatibleEnvironment
        }
    );

    // Exhausted budget, time limit, cancelled, superseded.
    let one = vec![mk_round(SourceSide::DiffBase, 1, 900, None, 1)];
    for (state, want) in [
        (
            RunBudgetState::BudgetExhausted,
            InconclusiveReason::BudgetExhausted,
        ),
        (RunBudgetState::Cancelled, InconclusiveReason::Cancelled),
        (RunBudgetState::Superseded, InconclusiveReason::Superseded),
    ] {
        let DecisionStep::Final(d) = decide_runtime_rounds(&one, &[], &policy, state) else {
            panic!("must not request another round when {state:?}");
        };
        assert_eq!(d.verdict, RuntimeVerdict::Inconclusive { reason: want });
    }

    let tiny_time = ComparisonPolicy {
        max_total_elapsed_ms: 40,
        ..ComparisonPolicy::default()
    };
    let DecisionStep::Final(time_d) =
        decide_runtime_rounds(&one, &[], &tiny_time, RunBudgetState::Active)
    else {
        panic!("must stop on elapsed time limit");
    };
    assert_eq!(
        time_d.verdict,
        RuntimeVerdict::Inconclusive {
            reason: InconclusiveReason::TimeLimitReached
        }
    );
}

#[test]
fn base_failure_on_field_a_does_not_mask_newly_broken_field_b_on_head() {
    let policy = ComparisonPolicy::default();
    let make = |side, round, a, b, ev| {
        let mut r = mk_round(side, round, a, None, ev);
        if let RoundOutcome::Observed { report, .. } = &mut r.outcome {
            report.observations[0]
                .scalars
                .insert("field_b".into(), ScalarValue::Integer(b));
        }

        r
    };
    // BASE fails order_total==200 (has 100), passes field_b==1.
    // HEAD passes order_total==200, breaks field_b==2 -> MUST be ConfirmedRegression.
    let rounds = vec![
        make(SourceSide::DiffBase, 1, 100, 1, 1),
        make(SourceSide::DiffBase, 2, 100, 1, 2),
        make(SourceSide::Head, 1, 200, 2, 3),
        make(SourceSide::Head, 2, 200, 2, 4),
    ];
    let expectations = vec![
        RuntimeExpectation::ScalarEquals {
            observation_id: "order-1".into(),
            field: "order_total".into(),
            expected: ScalarValue::Integer(200),
        },
        RuntimeExpectation::ScalarEquals {
            observation_id: "order-1".into(),
            field: "field_b".into(),
            expected: ScalarValue::Integer(1),
        },
    ];
    let DecisionStep::Final(decision) =
        decide_runtime_rounds(&rounds, &expectations, &policy, RunBudgetState::Active)
    else {
        panic!("expected final decision");
    };
    assert_eq!(decision.verdict, RuntimeVerdict::ConfirmedRegression);
    assert_eq!(decision.violated_expectations.len(), 1);
    assert!(
        decision.violated_expectations[0]
            .description
            .contains("field_b")
    );
}
