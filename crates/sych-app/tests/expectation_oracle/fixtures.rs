//! JSON oracle draft and CI-observation fixtures for `tests/expectation_oracle.rs`.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use sych_core::runtime_obs::{
    ObservationIdentity, RuntimeObservationReport, ScalarValue, ScenarioObservation,
};
use sych_core::{
    CiFacts, CiFormat, GitHashAlgorithm, GitObjectId, SchemaVersion, SourceSide, SourceSnapshotId,
    sha256,
};

use super::helpers::TEST_IMAGE;

pub(crate) fn qty_oracle_reply(excerpt: &str, max_allowed: i64) -> Value {
    let high = max_allowed + 1;
    let below = max_allowed - 1;
    json!({
        "scenarios": [{
            "criterion_id": "REQ-1",
            "supporting_excerpt": excerpt,
            "baseline_mode": "required",
            "checks": [
                { "kind": "http", "id": "qty_below", "method": "POST", "path": "/orders", "body": { "quantity": below } },
                { "kind": "http", "id": "qty_exact", "method": "POST", "path": "/orders", "body": { "quantity": max_allowed } },
                { "kind": "http", "id": "qty_over",  "method": "POST", "path": "/orders", "body": { "quantity": high } }
            ],
            "expectations": [
                {
                    "expectation_id": "exp-below",
                    "role": "task_requirement",
                    "field_label": format!("POST /orders quantity={below} status"),
                    "expectation": {
                        "kind": "scalar_equals",
                        "observation_id": "qty_below",
                        "field": "http_status",
                        "expected": { "type": "integer", "value": 200 }
                    }
                },
                {
                    "expectation_id": "exp-exact",
                    "role": "task_requirement",
                    "field_label": format!("POST /orders quantity={max_allowed} status"),
                    "expectation": {
                        "kind": "scalar_equals",
                        "observation_id": "qty_exact",
                        "field": "http_status",
                        "expected": { "type": "integer", "value": 200 }
                    }
                },
                {
                    "expectation_id": "exp-over",
                    "role": "task_requirement",
                    "field_label": format!("POST /orders quantity={high} status"),
                    "expectation": {
                        "kind": "scalar_equals",
                        "observation_id": "qty_over",
                        "field": "http_status",
                        "expected": { "type": "integer", "value": 400 }
                    }
                }
            ]
        }],
        "rejected": []
    })
}

pub(crate) fn head_ci_with_canary(
    source_snapshot_id: SourceSnapshotId,
    obs_canary: &str,
) -> CiFacts {
    CiFacts {
        schema_version: SchemaVersion,
        source_snapshot_id,
        format: CiFormat::RuntimeObservation,
        report: "ci:head-obs".into(),
        manifest: None,
        diagnostics: Vec::new(),
        tests: Vec::new(),
        build_success: Some(true),
        limitations: Vec::new(),
        coverage: Vec::new(),
        origin: None,
        terraform: None,
        runner: None,
        kubernetes: None,
        db_schema_snapshot: None,
        db_model_manifest: None,
        side: Some(SourceSide::Head),
        runtime_observations: Some(Box::new(RuntimeObservationReport {
            schema_version: SchemaVersion,
            identity: ObservationIdentity {
                commit_oid: GitObjectId::new(
                    GitHashAlgorithm::Sha1,
                    "2222222222222222222222222222222222222222",
                )
                .expect("oid"),
                side: SourceSide::Head,
                scenario_id: obs_canary.into(),
                input_digest: sha256(b"head-obs"),
                profile_name: "api-oracle".into(),
                runner_image_digest: TEST_IMAGE.into(),
                environment_digest: sha256(b"env"),
                seed: None,
            },
            observations: vec![ScenarioObservation {
                id: obs_canary.into(),
                scalars: BTreeMap::from([("secret".into(), ScalarValue::Text(obs_canary.into()))]),
                events: Vec::new(),
                exit_code: Some(0),
                truncated: false,
                truncation_notes: Vec::new(),
            }],
            artifacts: Vec::new(),
            truncated: false,
            truncation_notes: Vec::new(),
        })),
    }
}

pub(crate) fn bad_oracle_draft() -> Value {
    json!({
        "scenarios": [
            {
                "criterion_id": "REQ-1",
                "supporting_excerpt": "totally invented excerpt not present in task.md",
                "baseline_mode": "required",
                "checks": [{ "kind": "http", "id": "q10", "method": "POST", "path": "/orders", "body": { "quantity": 10 } }],
                "expectations": [{
                    "expectation_id": "e1",
                    "role": "task_requirement",
                    "field_label": "status",
                    "expectation": { "kind": "scalar_equals", "observation_id": "q10", "field": "http_status", "expected": { "type": "integer", "value": 200 } }
                }]
            },
            {
                "criterion_id": "REQ-3",
                "supporting_excerpt": "Purge expired orders via DELETE /admin/purge.",
                "baseline_mode": "required",
                "checks": [{ "kind": "http", "id": "purge", "method": "DELETE", "path": "/admin/purge" }],
                "expectations": [{
                    "expectation_id": "e3",
                    "role": "task_requirement",
                    "field_label": "purge status",
                    "expectation": { "kind": "scalar_equals", "observation_id": "purge", "field": "http_status", "expected": { "type": "integer", "value": 204 } }
                }]
            }
        ],
        "rejected": [{
            "criterion_id": "REQ-2",
            "reason_code": "VAGUE_OR_UNTESTABLE",
            "detail": "Subjective criterion cannot be turned into an objective runtime assertion."
        }]
    })
}

pub(crate) fn profile_and_healthz_draft() -> Value {
    json!({
        "scenarios": [
            {
                "criterion_id": "REQ-1",
                "supporting_excerpt": "Update GET /profile to return schema_version 2 while preserving currency USD.",
                "baseline_mode": "required",
                "checks": [{ "kind": "http", "id": "profile", "method": "GET", "path": "/profile" }],
                "expectations": [
                    {
                        "expectation_id": "exp-schema",
                        "role": "task_requirement",
                        "field_label": "profile.schema_version",
                        "expectation": { "kind": "scalar_equals", "observation_id": "profile", "field": "schema_version", "expected": { "type": "integer", "value": 2 } }
                    },
                    {
                        "expectation_id": "exp-currency",
                        "role": "regression_invariant",
                        "field_label": "profile.currency",
                        "expectation": { "kind": "scalar_equals", "observation_id": "profile", "field": "currency", "expected": { "type": "text", "value": "USD" } }
                    }
                ]
            },
            {
                "criterion_id": "REQ-2",
                "supporting_excerpt": "Add brand-new GET /healthz returning HTTP 200.",
                "baseline_mode": "optional_for_new_operation",
                "checks": [{ "kind": "http", "id": "healthz", "method": "GET", "path": "/healthz" }],
                "expectations": [{
                    "expectation_id": "exp-healthz",
                    "role": "task_requirement",
                    "field_label": "GET /healthz status",
                    "expectation": { "kind": "scalar_equals", "observation_id": "healthz", "field": "http_status", "expected": { "type": "integer", "value": 200 } }
                }]
            }
        ],
        "rejected": []
    })
}
