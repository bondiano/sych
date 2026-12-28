//! Scripted model providers and execution fixtures for `invariants_pass` e2e tests.

use std::collections::BTreeMap;

use serde_json::json;
use sych_core::CiFormat;
use sych_core::config::{Execution, ExecutionProfile, ProfileArg};
use sych_core::model::{ModelReply, ModelRequest};

use super::harness::reply;
use super::support::{empty_discovery, find_ev, find_ref, invariant_draft_json};

pub fn enabled_docker_execution() -> Execution {
    Execution {
        enabled: true,
        allowed_profiles: vec!["focused".into()],
        profiles: BTreeMap::from([(
            "focused".into(),
            ExecutionProfile {
                image: "alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc"
                    .into(),
                executable: "/bin/sh".into(),
                args: vec![
                    ProfileArg::Literal("-c".into()),
                    ProfileArg::Literal("true".into()),
                ],
                timeout_seconds: 30,
                report: Some(CiFormat::SychManifest),
                memory_mb: 256,
                cpu_millis: 500,
                pids: 64,
                compare_base: true,
                structured_observations: false,
                seed: None,
                stability: None,
                expectations: Vec::new(),
                typed_checks: None,
                environment_recipe: None,
                platform: None,
            },
        )]),
        max_kept_checks_per_review: None,
        max_kept_check_seconds: None,
        remote_dispatch: None,
    }
}

pub fn state_static_and_hypothesis_provider(request: &ModelRequest) -> ModelReply {
    match request.schema_name.as_str() {
        "discovery" => empty_discovery(),
        "business_invariant_review" => {
            let src = find_ref(request, "BASE", "src/lib.rs");
            let chg = find_ref(request, "HEAD", "src/lib.rs");
            let c1 = invariant_draft_json(
                "state_transition",
                "Cancelled orders are terminal and cannot transition to Paid",
                "mark_paid sets status to Paid without checking current status",
                (&src.0, src.1),
                (&chg.0, chg.1),
                None,
            );
            let c2 = invariant_draft_json(
                "state_transition",
                "Paid orders cannot be refunded twice",
                "potential second transition hypothesis",
                (&src.0, src.1),
                (&chg.0, chg.1),
                None,
            );
            reply(
                &json!({
                    "candidates": [c1, c2],
                    "context_requests": [],
                    "unresolved_questions": []
                })
                .to_string(),
            )
        }
        "candidate_verdicts" => {
            let src = find_ref(request, "BASE", "src/lib.rs");
            let chg = find_ref(request, "HEAD", "src/lib.rs");
            reply(
                &json!({
                    "verdicts": [
                        {
                            "candidate_id": "cand-1",
                            "verdict": "CONFIRMED",
                            "category": "DEFECT",
                            "severity": "HIGH",
                            "support": "STATIC_TRACE",
                            "title": "Cancelled order can transition to Paid",
                            "explanation": "mark_paid dropped the OrderStatus::Pending guard.",
                            "anchors": [
                                {"ref_id": chg.0, "start_line": chg.1, "end_line": chg.1},
                                {"ref_id": src.0, "start_line": src.1, "end_line": src.1}
                            ],
                            "evidence_ids": [],
                            "alternatives_checked": ["no caller guard"],
                            "suggested_action": "Restore match on OrderStatus::Pending.",
                            "validation_expectation": "mark_paid on Cancelled returns Err.",
                            "limitations": [],
                            "suggested_change": null,
                            "unverified_external_assumptions": [],
                            "same_defect_as": null
                        },
                        {
                            "candidate_id": "cand-2",
                            "verdict": "UNRESOLVED",
                            "category": "DEFECT",
                            "severity": "MEDIUM",
                            "support": "SEMANTIC_ARGUMENT",
                            "title": "Unconfirmed refund hypothesis",
                            "explanation": "Refund path is not shown in the diff.",
                            "anchors": [],
                            "evidence_ids": [],
                            "alternatives_checked": [],
                            "suggested_action": "Inspect refund callers.",
                            "validation_expectation": "Add state transition test.",
                            "limitations": ["refund callers outside diff"],
                            "suggested_change": null,
                            "unverified_external_assumptions": [],
                            "same_defect_as": null
                        }
                    ],
                    "context_requests": []
                })
                .to_string(),
            )
        }
        other => panic!("unexpected schema: {other}"),
    }
}

pub fn idempotency_executed_provider(request: &ModelRequest) -> ModelReply {
    match request.schema_name.as_str() {
        "discovery" => empty_discovery(),
        "business_invariant_review" => {
            let src = find_ref(request, "HEAD", "src/gateway.rs");
            let chg = find_ref(request, "HEAD", "src/billing.rs");
            let focused = json!({
                "name": "retry_does_not_double_charge",
                "domain": "idempotency",
                "invariant_statement": "charge at most once per order_id",
                "setup": "gateway times out after applying first charge",
                "action": "call settle(order_1, 500)",
                "expected_events": ["charge_once"],
                "target_tests": []
            });
            let draft = invariant_draft_json(
                "idempotency",
                "Gateway::charge posts without an idempotency key; timeout retries double-charge",
                "settle retries on Timeout without idempotency protection",
                (&src.0, src.1),
                (&chg.0, chg.1),
                Some(&focused),
            );
            reply(
                &json!({
                    "candidates": [draft],
                    "context_requests": [],
                    "unresolved_questions": []
                })
                .to_string(),
            )
        }
        "candidate_verdicts" => {
            let src = find_ref(request, "HEAD", "src/gateway.rs");
            let chg = find_ref(request, "HEAD", "src/billing.rs");
            let ev_ids: Vec<String> = find_ev(request, "isolated executed test counterexample")
                .into_iter()
                .collect();
            reply(
                &json!({
                    "verdicts": [{
                        "candidate_id": "cand-1",
                        "verdict": "CONFIRMED",
                        "category": "DEFECT",
                        "severity": "HIGH",
                        "support": "EXECUTED_COUNTEREXAMPLE",
                        "title": "Retry loop double-charges on timeout",
                        "explanation": "Isolated test observed 2 charges on HEAD vs 1 on BASE.",
                        "anchors": [
                            {"ref_id": chg.0, "start_line": chg.1, "end_line": chg.1},
                            {"ref_id": src.0, "start_line": src.1, "end_line": src.1}
                        ],
                        "evidence_ids": ev_ids,
                        "alternatives_checked": ["checked Gateway::charge headers"],
                        "suggested_action": "Pass an Idempotency-Key header.",
                        "validation_expectation": "Retry reuses Idempotency-Key.",
                        "limitations": [],
                        "suggested_change": null,
                        "unverified_external_assumptions": [],
                        "same_defect_as": null
                    }],
                    "context_requests": []
                })
                .to_string(),
            )
        }
        other => panic!("unexpected schema: {other}"),
    }
}
