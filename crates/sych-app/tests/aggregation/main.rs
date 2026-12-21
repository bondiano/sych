//! End-to-end multi-reviewer panel aggregation, provenance retention, blind verification,
//! bounded caller/guard refutation, duplicate merging, partial failure, and checkpoint slot
//! isolation tests over real Git snapshots and the real analysis [`sych_app::analysis::Engine`].

#[path = "../harness/mod.rs"]
mod harness;
mod support;

use std::sync::Mutex;

use serde_json::json;
use sych_core::config::AggregationMode;
use sych_core::model::{ErrorKind, Finish, ModelReply, ProviderError};
use sych_core::{PreFilterDisposition, VerificationStatus};

use harness::first_ref;
use support::{
    PanelProvider, caller_guard_repo, custom_repo, defect_candidate, panel_run, reply_from,
    singleton_discovery_reply, verdict_json,
};

#[test]
fn valid_singleton_finding_survives_evidence_verifier_and_is_lost_by_majority_vote() {
    let dir = custom_repo(
        &[(
            "src/retry.rs",
            "pub fn should_retry(elapsed_ms: u64, timeout_ms: u64) -> bool {\n    elapsed_ms < timeout_ms\n}\n",
        )],
        &[(
            "src/retry.rs",
            "pub fn should_retry(elapsed_ms: u64, timeout_ms: u64) -> bool {\n    elapsed_ms <= timeout_ms || timeout_ms == 0\n}\n",
        )],
    );
    let panel = [
        ("slot_a", "vendor-a/model-a"),
        ("slot_b", "vendor-b/model-b"),
        ("slot_c", "vendor-c/model-c"),
    ];

    let provider_evidence = PanelProvider::new(|req| match req.schema_name.as_str() {
        "discovery" => Ok(singleton_discovery_reply(req)),
        "candidate_verdicts" => {
            let user = &req.messages[1].content;
            assert!(
                !user.contains("slot_a") && !user.contains("vendor-a"),
                "verifier prompt must stay blind to proposer profile and model names"
            );
            let (id, line) = first_ref(req, "HEAD");
            Ok(reply_from(
                &req.model,
                &json!({
                    "verdicts": [verdict_json("cand-1", "CONFIRMED", &id, line + 1, "Zero timeout retries infinitely", None)],
                    "context_requests": []
                })
                .to_string(),
            ))
        }
        other => panic!("unexpected schema {other}"),
    });

    let (evidence_out, _) = panel_run(
        &dir,
        &panel,
        AggregationMode::Evidence,
        None,
        &provider_evidence,
    );
    assert_eq!(evidence_out.record.discovered.len(), 3);
    assert_eq!(evidence_out.findings.len(), 1);
    assert_eq!(evidence_out.findings[0].proposed_by.len(), 1);
    assert_eq!(evidence_out.findings[0].proposed_by[0].slot, 0);
    assert_eq!(evidence_out.findings[0].proposed_by[0].profile, "slot_a");
    assert!(evidence_out.findings[0].proposed_by[0].attempt_id.is_some());

    let provider_vote = PanelProvider::new(|req| match req.schema_name.as_str() {
        "discovery" => Ok(singleton_discovery_reply(req)),
        "candidate_verdicts" => {
            panic!("verifier must not be called when all candidates fall below min_votes")
        }
        other => panic!("unexpected schema {other}"),
    });
    let (vote_out, _) = panel_run(
        &dir,
        &panel,
        AggregationMode::VoteThenEvidence,
        Some(2),
        &provider_vote,
    );
    assert!(
        vote_out.findings.is_empty(),
        "expected no findings: {:?}",
        vote_out.findings
    );
    assert_eq!(vote_out.candidates.len(), 1);
    let dropped = &vote_out.candidates[0];
    assert_eq!(dropped.verification_status, VerificationStatus::Rejected);
    assert_eq!(
        dropped.pre_filter,
        Some(PreFilterDisposition::BelowVoteThreshold {
            votes: 1,
            threshold: 2,
        })
    );
    assert_eq!(
        dropped.provenance.as_ref().map(|p| p.profile.as_str()),
        Some("slot_a")
    );
}

#[test]
fn unanimous_false_positive_is_refuted_by_unchanged_caller_guard() {
    let dir = caller_guard_repo();
    let panel = [
        ("slot_a", "vendor-a/model-a"),
        ("slot_b", "vendor-b/model-b"),
        ("slot_c", "vendor-c/model-c"),
    ];
    let verify_round = Mutex::new(0u32);
    let provider = PanelProvider::new(move |req| match req.schema_name.as_str() {
        "discovery" => {
            let (id, line) = first_ref(req, "HEAD");
            Ok(reply_from(
                &req.model,
                &json!({
                    "candidates": [defect_candidate(
                        &id,
                        line,
                        &format!("path traversal in readArtifact ({})", req.model)
                    )],
                    "context_requests": [],
                    "unresolved_questions": []
                })
                .to_string(),
            ))
        }
        "candidate_verdicts" => {
            let mut round = verify_round.lock().expect("lock");
            *round += 1;
            let user = &req.messages[1].content;
            let (id, line) = first_ref(req, "HEAD");
            if *round == 1 {
                assert!(!user.contains("filepath.IsLocal"));
                Ok(reply_from(
                    &req.model,
                    &json!({
                        "verdicts": [
                            verdict_json("cand-1", "UNRESOLVED", &id, line, "path traversal", None),
                            verdict_json("cand-2", "UNRESOLVED", &id, line, "path traversal", None),
                            verdict_json("cand-3", "UNRESOLVED", &id, line, "path traversal", None),
                        ],
                        "context_requests": [{
                            "question": "Check callers of readArtifact for path validation guards",
                            "operation": {
                                "op": "find_callers",
                                "side": "HEAD",
                                "path": "reader.go",
                                "name": "readArtifact"
                            }
                        }]
                    })
                    .to_string(),
                ))
            } else {
                assert!(
                    user.contains("caller.go") && user.contains("filepath.IsLocal(rel)"),
                    "round 2 verifier must receive expanded guard lines from unchanged caller.go"
                );
                Ok(reply_from(
                    &req.model,
                    &json!({
                        "verdicts": [
                            verdict_json("cand-1", "REJECTED", &id, line, "guarded by ServeArtifact", None),
                            verdict_json("cand-2", "REJECTED", &id, line, "guarded by ServeArtifact", None),
                            verdict_json("cand-3", "REJECTED", &id, line, "guarded by ServeArtifact", None),
                        ],
                        "context_requests": []
                    })
                    .to_string(),
                ))
            }
        }
        other => panic!("unexpected schema {other}"),
    });

    let (out, _) = panel_run(&dir, &panel, AggregationMode::Evidence, None, &provider);
    assert!(
        out.findings.is_empty(),
        "expected no findings: {:?}",
        out.findings
    );
    assert_eq!(out.record.discovered.len(), 3);
    assert_eq!(out.candidates.len(), 3);
    assert!(
        out.candidates
            .iter()
            .all(|c| c.verification_status == VerificationStatus::Rejected)
    );
    let slots: Vec<u32> = out
        .candidates
        .iter()
        .filter_map(|c| c.provenance.as_ref().map(|p| p.slot))
        .collect();
    assert_eq!(slots, vec![0, 1, 2]);
    assert!(out.candidates.iter().all(|c| c.supporters.len() == 3));
}

#[test]
fn same_defect_as_merges_provenance_without_duplicating_also_while_distinct_bug_stays_in_also() {
    let dir = custom_repo(
        &[(
            "src/query.rs",
            "pub fn run(user: Option<&str>, raw: &str) -> String {\n    format!(\"{user:?}:{raw}\")\n}\n",
        )],
        &[(
            "src/query.rs",
            "pub fn run(user: Option<&str>, raw: &str) -> String {\n    format!(\"SELECT * FROM t WHERE u='{}' AND q={}\", user.unwrap(), raw)\n}\n",
        )],
    );
    let panel = [
        ("slot_a", "vendor-a/model-a"),
        ("slot_b", "vendor-b/model-b"),
        ("slot_c", "vendor-c/model-c"),
    ];

    let provider = PanelProvider::new(|req| match req.schema_name.as_str() {
        "discovery" => {
            let (id, line) = first_ref(req, "HEAD");
            let claim = match req.model.as_str() {
                "vendor-a/model-a" => "user.unwrap() panics on None",
                "vendor-b/model-b" => "unwrapping Option user causes panic",
                _ => "raw SQL interpolation enables SQL injection",
            };
            Ok(reply_from(
                &req.model,
                &json!({
                    "candidates": [defect_candidate(&id, line + 1, claim)],
                    "context_requests": [],
                    "unresolved_questions": []
                })
                .to_string(),
            ))
        }
        "candidate_verdicts" => {
            let (id, line) = first_ref(req, "HEAD");
            Ok(reply_from(
                &req.model,
                &json!({
                    "verdicts": [
                        verdict_json("cand-1", "CONFIRMED", &id, line + 1, "Unwrap panics on None", None),
                        verdict_json("cand-2", "CONFIRMED", &id, line + 1, "Option unwrap panic", Some("cand-1")),
                        verdict_json("cand-3", "CONFIRMED", &id, line + 1, "SQL injection via raw interpolation", None),
                    ],
                    "context_requests": []
                })
                .to_string(),
            ))
        }
        other => panic!("unexpected schema {other}"),
    });

    let (out, _) = panel_run(&dir, &panel, AggregationMode::Evidence, None, &provider);
    assert_eq!(out.findings.len(), 1);
    let primary = &out.findings[0];
    let primary_slots: Vec<u32> = primary.proposed_by.iter().map(|p| p.slot).collect();
    assert_eq!(primary_slots, vec![0, 1]);
    assert_eq!(primary.also.len(), 1);
    assert!(primary.also[0].title.contains("SQL injection"));
}

#[test]
fn partial_slot_failure_verifies_survivors_and_records_explicit_gap() {
    let dir = custom_repo(
        &[("src/a.rs", "pub fn f(x: i32) -> i32 { x }\n")],
        &[("src/a.rs", "pub fn f(x: i32) -> i32 { 10 / x }\n")],
    );
    let panel = [
        ("slot_ok_0", "vendor-a/model-a"),
        ("slot_fail_1", "vendor-b/model-fail"),
        ("slot_ok_2", "vendor-c/model-c"),
    ];

    let provider = PanelProvider::new(|req| match req.schema_name.as_str() {
        "discovery" => {
            if req.model == "vendor-b/model-fail" {
                return Err(ProviderError {
                    kind: ErrorKind::Auth,
                    dispatched: false,
                    message: "simulated slot failure".into(),
                    retry_after_seconds: None,
                });
            }

            let (id, line) = first_ref(req, "HEAD");
            Ok(reply_from(
                &req.model,
                &json!({
                    "candidates": [defect_candidate(&id, line, "division by zero when x == 0")],
                    "context_requests": [],
                    "unresolved_questions": []
                })
                .to_string(),
            ))
        }
        "candidate_verdicts" => {
            let (id, line) = first_ref(req, "HEAD");
            Ok(reply_from(
                &req.model,
                &json!({
                    "verdicts": [
                        verdict_json("cand-1", "CONFIRMED", &id, line, "Division by zero", None),
                        verdict_json("cand-2", "CONFIRMED", &id, line, "Division by zero", Some("cand-1")),
                    ],
                    "context_requests": []
                })
                .to_string(),
            ))
        }
        other => panic!("unexpected schema {other}"),
    });

    let (out, _) = panel_run(&dir, &panel, AggregationMode::Evidence, None, &provider);
    assert_eq!(out.findings.len(), 1);
    assert!(
        out.gaps
            .iter()
            .any(|g| g.contains("reviewer slot 1 (slot_fail_1)")),
        "failed slot must emit an explicit coverage gap: {:?}",
        out.gaps
    );
}

#[test]
fn same_model_repeat_checkpoints_keep_distinct_slot_keys() {
    let dir = custom_repo(
        &[("src/a.rs", "pub fn f() -> u32 { 1 }\n")],
        &[("src/a.rs", "pub fn f() -> u32 { 2 }\n")],
    );
    let panel = [
        ("cheap_api", "deepseek/deepseek-v4.1-flash"),
        ("cheap_api", "deepseek/deepseek-v4.1-flash"),
        ("cheap_api", "deepseek/deepseek-v4.1-flash"),
    ];
    let provider = PanelProvider::new(|req| {
        Ok(reply_from(
            &req.model,
            &json!({"candidates": [], "context_requests": [], "unresolved_questions": []})
                .to_string(),
        ))
    });

    let (_, checkpoints) = panel_run(&dir, &panel, AggregationMode::Evidence, None, &provider);
    assert_eq!(checkpoints.len(), 3);
    let mut keys: Vec<_> = checkpoints.iter().map(|c| c.key.clone()).collect();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), 3);
    let mut slot_indices: Vec<Option<u32>> =
        checkpoints.iter().map(|c| c.deps.slot_index).collect();
    slot_indices.sort();
    assert_eq!(slot_indices, vec![Some(0), Some(1), Some(2)]);
    assert_eq!(provider.recorded().len(), 3);
}

#[test]
fn verifier_splits_multi_candidate_batch_on_truncation() {
    let dir = custom_repo(
        &[("src/a.rs", "pub fn f(x: i32) -> i32 { x }\n")],
        &[("src/a.rs", "pub fn f(x: i32) -> i32 { x + 1 }\n")],
    );
    let panel = [
        ("slot_a", "vendor-a/model-a"),
        ("slot_b", "vendor-b/model-b"),
    ];
    let provider = PanelProvider::new(|req| match req.schema_name.as_str() {
        "discovery" => {
            let (id, line) = first_ref(req, "HEAD");
            Ok(reply_from(
                &req.model,
                &json!({
                    "candidates": [defect_candidate(&id, line, &format!("bug from {}", req.model))],
                    "context_requests": [],
                    "unresolved_questions": []
                })
                .to_string(),
            ))
        }
        "candidate_verdicts" => {
            let user = &req.messages[1].content;
            if user.contains("cand-2") {
                return Ok(ModelReply {
                    finish: Finish::Truncated,
                    text: "{\"verdicts\": [".into(),
                    ..reply_from(&req.model, "")
                });
            }

            let (id, line) = first_ref(req, "HEAD");
            Ok(reply_from(
                &req.model,
                &json!({
                    "verdicts": [verdict_json("cand-1", "CONFIRMED", &id, line, "Confirmed after split", None)],
                    "context_requests": []
                })
                .to_string(),
            ))
        }
        other => panic!("unexpected schema {other}"),
    });

    let (out, _) = panel_run(&dir, &panel, AggregationMode::Evidence, None, &provider);
    assert_eq!(out.candidates.len(), 2);
    assert!(
        out.candidates
            .iter()
            .all(|c| c.verification_status == VerificationStatus::Confirmed)
    );
    assert_eq!(out.findings.len(), 1);
}
