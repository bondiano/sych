//! Unit tests for `#370` head-blind expectation derivation, validation, caching, and field-scoped evaluation.

use std::collections::BTreeMap;

use schemars::schema_for;
use serde_json::json;

use crate::requirements::{LineRange, parse_requirements_markdown};
use crate::runtime_decision::{
    ComparisonPolicy, RoundOutcome, RoundRecord, RunBudgetState, RuntimeExpectation,
};
use crate::runtime_obs::{
    ObservationIdentity, RuntimeObservationReport, ScalarValue, ScenarioObservation,
};
use crate::typed_checks::{
    HttpCheckPolicy, HttpCheckSpec, HttpMethod, TypedCheckPlan, TypedCheckSpec, TypedChecksProfile,
};
use crate::{
    GitHashAlgorithm, GitObjectId, Redactor, ReviewLanguage, SchemaVersion, SourceSide, sha256,
};

use super::*;

fn sample_contract() -> TypedChecksProfile {
    TypedChecksProfile {
        http: Some(HttpCheckPolicy {
            base_url: Some("http://127.0.0.1:8080".into()),
            allowed_methods: vec![HttpMethod::Post, HttpMethod::Get],
            allowed_path_prefixes: vec!["/orders".into()],
            allowed_request_headers: vec!["Idempotency-Key".into()],
            max_request_body_bytes: 4096,
            max_response_body_bytes: 32_768,
            timeout_ms: 5000,
        }),
        sql: None,
        functional: None,
        browser: None,
        checks: Vec::new(),
        derive_expectations: true,
    }
}

fn obs_report(
    side: SourceSide,
    obs_id: &str,
    scalars: BTreeMap<String, ScalarValue>,
) -> RuntimeObservationReport {
    let ch = if side == SourceSide::DiffBase {
        "1"
    } else {
        "2"
    };
    RuntimeObservationReport {
        schema_version: SchemaVersion,
        identity: ObservationIdentity {
            commit_oid: GitObjectId::new(GitHashAlgorithm::Sha1, &ch.repeat(40)).expect("oid"),
            side,
            scenario_id: "orders".into(),
            input_digest: sha256(b"in"),
            profile_name: "orders".into(),
            runner_image_digest: "alpine:3.20@sha256:0000000000000000000000000000000000000000000000000000000000000000".into(),
            environment_digest: sha256(b"env"),
            seed: None,
        },
        observations: vec![ScenarioObservation {
            id: obs_id.into(),
            scalars,
            events: Vec::new(),
            exit_code: Some(0),
            truncated: false,
            truncation_notes: Vec::new(),
        }],
        artifacts: Vec::new(),
        truncated: false,
        truncation_notes: Vec::new(),
    }
}

#[test]
fn derivation_input_rejects_head_observations_and_cache_key_tracks_requirements_edits() {
    let doc = parse_requirements_markdown(
        "task.md",
        "- [ ] Accept quantity 1..=10 and reject >10 with HTTP 400\n",
        Redactor::builtin(),
    )
    .expect("doc");
    let contract = sample_contract();
    let head_obs = vec![obs_report(SourceSide::Head, "check", BTreeMap::new())];
    assert!(
        ExpectationDerivationInput::new(&doc, "orders", &contract, &head_obs, ReviewLanguage::En)
            .is_err(),
        "must reject non-DIFF_BASE observations"
    );

    let base_obs = vec![obs_report(SourceSide::DiffBase, "check", BTreeMap::new())];
    let in1 =
        ExpectationDerivationInput::new(&doc, "orders", &contract, &base_obs, ReviewLanguage::En)
            .expect("ok");
    let k1 = in1.cache_key().expect("key1");

    let edited_doc = parse_requirements_markdown(
        "task.md",
        "- [ ] Accept quantity 1..=12 and reject >12 with HTTP 400\n",
        Redactor::builtin(),
    )
    .expect("doc2");
    let in2 = ExpectationDerivationInput::new(
        &edited_doc,
        "orders",
        &contract,
        &base_obs,
        ReviewLanguage::En,
    )
    .expect("ok2");
    let k2 = in2.cache_key().expect("key2");
    assert_ne!(k1.cache_digest, k2.cache_digest);

    let schema = schema_for!(OracleDraft);
    assert!(
        serde_json::to_string(&schema)
            .expect("json")
            .contains("supporting_excerpt")
    );
}

#[test]
fn validator_rejects_fabricated_quotes_vague_criteria_and_unsupported_operations() {
    let doc = parse_requirements_markdown(
        "task.md",
        "- [ ] Accept quantity 1..=10 and reject >10 with HTTP 400\n\
         - [ ] Make the UX feel snappy\n\
         - [ ] Delete all old records via /admin/wipe\n",
        Redactor::builtin(),
    )
    .expect("doc");
    let contract = sample_contract();
    let input = ExpectationDerivationInput::new(&doc, "orders", &contract, &[], ReviewLanguage::En)
        .expect("input");
    let key = input.cache_key().expect("key");

    let draft = OracleDraft {
        scenarios: vec![
            // Fabricated quote not in REQ-1 text -> rejected.
            DerivedScenarioDraft {
                criterion_id: "REQ-1".into(),
                supporting_excerpt: "non-existent fabricated quote".into(),
                baseline_mode: BaselineMode::Required,
                checks: vec![TypedCheckSpec::Http(HttpCheckSpec {
                    id: "qty_11".into(),
                    method: HttpMethod::Post,
                    path: "/orders".into(),
                    query: BTreeMap::new(),
                    headers: BTreeMap::new(),
                    body: Some(json!({"qty": 11})),
                    extract_headers: Vec::new(),
                    extract_json: BTreeMap::new(),
                })],
                expectations: vec![TaggedExpectationDraft {
                    expectation_id: "e1".into(),
                    role: ExpectationRole::TaskRequirement,
                    field_label: "http.status".into(),
                    expectation: RuntimeExpectation::ScalarEquals {
                        observation_id: "qty_11".into(),
                        field: "http.status".into(),
                        expected: ScalarValue::Integer(400),
                    },
                }],
            },
            // Vague criterion with empty checks -> rejected.
            DerivedScenarioDraft {
                criterion_id: "REQ-2".into(),
                supporting_excerpt: "UX feel snappy".into(),
                baseline_mode: BaselineMode::Required,
                checks: Vec::new(),
                expectations: Vec::new(),
            },
            // Disallowed HTTP DELETE /admin/wipe -> rejected.
            DerivedScenarioDraft {
                criterion_id: "REQ-3".into(),
                supporting_excerpt: "Delete all old records".into(),
                baseline_mode: BaselineMode::Required,
                checks: vec![TypedCheckSpec::Http(HttpCheckSpec {
                    id: "wipe".into(),
                    method: HttpMethod::Delete,
                    path: "/admin/wipe".into(),
                    query: BTreeMap::new(),
                    headers: BTreeMap::new(),
                    body: None,
                    extract_headers: Vec::new(),
                    extract_json: BTreeMap::new(),
                })],
                expectations: vec![TaggedExpectationDraft {
                    expectation_id: "e3".into(),
                    role: ExpectationRole::TaskRequirement,
                    field_label: "http.status".into(),
                    expectation: RuntimeExpectation::ScalarEquals {
                        observation_id: "wipe".into(),
                        field: "http.status".into(),
                        expected: ScalarValue::Integer(200),
                    },
                }],
            },
        ],
        rejected: Vec::new(),
    };

    let frozen = validate_oracle_draft(&input, &key, draft, Redactor::builtin());
    assert_eq!(frozen.derived_scenarios, []);
    assert_eq!(frozen.rejected_criteria.len(), 3);
    assert_eq!(
        frozen.rejected_criteria[0].reason_code,
        REASON_FABRICATED_QUOTE
    );
    assert_eq!(
        frozen.rejected_criteria[1].reason_code,
        REASON_VAGUE_OR_UNTESTABLE
    );
    assert_eq!(
        frozen.rejected_criteria[2].reason_code,
        REASON_UNSUPPORTED_OPERATION
    );
}

fn paired_field_scenario() -> DerivedRequirementScenario {
    DerivedRequirementScenario {
        criterion_id: "REQ-1".into(),
        source_lines: LineRange { start: 1, end: 1 },
        supporting_excerpt: "update field A to 200".into(),
        baseline_mode: BaselineMode::Required,
        typed_plan: TypedCheckPlan {
            schema_version: SchemaVersion,
            checks: Vec::new(),
        },
        expectations: vec![
            TaggedExpectation {
                expectation_id: "req_a".into(),
                role: ExpectationRole::TaskRequirement,
                field_label: "field_a".into(),
                expectation: RuntimeExpectation::ScalarEquals {
                    observation_id: "op".into(),
                    field: "field_a".into(),
                    expected: ScalarValue::Integer(200),
                },
            },
            TaggedExpectation {
                expectation_id: "inv_b".into(),
                role: ExpectationRole::RegressionInvariant,
                field_label: "field_b".into(),
                expectation: RuntimeExpectation::ScalarEquals {
                    observation_id: "op".into(),
                    field: "field_b".into(),
                    expected: ScalarValue::Text("ok".into()),
                },
            },
        ],
    }
}

fn obs_round(side: SourceSide, round: u32, report: RuntimeObservationReport) -> RoundRecord {
    RoundRecord {
        side,
        round,
        elapsed_ms: 10,
        outcome: RoundOutcome::Observed {
            report: Box::new(report),
            evidence_id: None,
        },
    }
}

#[test]
fn field_scoped_evaluator_never_excuses_unrelated_field_b() {
    let scenario = paired_field_scenario();
    let policy = ComparisonPolicy::default();
    let digest = sha256(b"cache");

    let base_r = obs_report(
        SourceSide::DiffBase,
        "op",
        BTreeMap::from([
            ("field_a".into(), ScalarValue::Integer(100)),
            ("field_b".into(), ScalarValue::Text("ok".into())),
        ]),
    );
    let head_r = obs_report(
        SourceSide::Head,
        "op",
        BTreeMap::from([
            ("field_a".into(), ScalarValue::Integer(200)),
            ("field_b".into(), ScalarValue::Text("corrupt".into())),
        ]),
    );
    let rounds = vec![
        obs_round(SourceSide::DiffBase, 1, base_r.clone()),
        obs_round(SourceSide::DiffBase, 2, base_r),
        obs_round(SourceSide::Head, 1, head_r.clone()),
        obs_round(SourceSide::Head, 2, head_r),
    ];
    let out =
        evaluate_derived_scenario(&scenario, &rounds, &policy, RunBudgetState::Active, &digest);
    assert_eq!(out.verdict, RequirementRuntimeVerdict::ConfirmedRegression);
    assert_eq!(
        out.field_outcomes[0].verdict,
        RequirementRuntimeVerdict::IntendedChangeMatched
    );
    assert_eq!(
        out.field_outcomes[1].verdict,
        RequirementRuntimeVerdict::ConfirmedRegression
    );
}

#[test]
fn missing_baseline_new_operation_satisfies_without_claiming_regression() {
    let mut new_ep = paired_field_scenario();
    new_ep.baseline_mode = BaselineMode::OptionalForNewOperation;
    new_ep.expectations.truncate(1);
    let policy = ComparisonPolicy::default();
    let digest = sha256(b"cache");
    let head_only_ok = obs_report(
        SourceSide::Head,
        "op",
        BTreeMap::from([("field_a".into(), ScalarValue::Integer(200))]),
    );
    let new_rounds = vec![
        RoundRecord {
            side: SourceSide::DiffBase,
            round: 1,
            elapsed_ms: 10,
            outcome: RoundOutcome::InfrastructureFailure {
                detail: "404 endpoint does not exist on DIFF_BASE".into(),
            },
        },
        obs_round(SourceSide::Head, 1, head_only_ok.clone()),
        obs_round(SourceSide::Head, 2, head_only_ok),
    ];
    let no_base = evaluate_derived_scenario(
        &new_ep,
        &new_rounds,
        &policy,
        RunBudgetState::Active,
        &digest,
    );
    assert_eq!(
        no_base.verdict,
        RequirementRuntimeVerdict::RequirementSatisfiedNoBaseline
    );
}
