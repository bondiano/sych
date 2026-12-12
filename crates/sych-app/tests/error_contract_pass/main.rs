//! End-to-end bounded `error_contract@1` pass tests with a scripted provider:
//! 1. Swallowed error with green CI & clean lint -> separate channels, VIOLATED + confirmed DEFECT
//!    + named error-path test.
//! 2. Intentional documented contract change -> SUPPORTED, 0 findings, 0 verify calls.
//! 3. Unavailable LSP + missing evidence -> UNKNOWN with concrete error-path test named in
//!    `next_evidence_needed`.
//! 4. Unrelated change -> 0 `error_contract_review` model calls.
//! 5. Markdown rendering keeps Lint status, CI status and Contract evidence separate, and PR edits
//!    cannot disable `error_contracts.enabled` on the target tip.

use serde_json::{Value, json};
use sych_app::render;
use sych_core::model::{ModelReply, ModelRequest, ProviderError};
use sych_core::{FindingCategory, ObligationStatus, Recommendation, ReportView};

#[path = "../harness/mod.rs"]
mod harness;
mod support;

use harness::{first_ref, reply};
use support::{
    SEEN_PROMPTS, build_repo, empty_review_or_discovery, green_ci_and_lint, record_prompt,
    run_engine,
};

fn swallowed_error_reply(request: &ModelRequest) -> Value {
    record_prompt(request);
    match request.schema_name.as_str() {
        "error_contract_review" => {
            let (head_ref, start) = first_ref(request, "HEAD");
            json!({
                "assessment": {
                    "obligation_id": "ob-1",
                    "applicability": "APPLIES",
                    "proposed_status": "VIOLATED",
                    "criterion_results": [{
                        "criterion_id": "c-1",
                        "status": "NOT_MET",
                        "anchors": [{"ref_id": head_ref, "start_line": start, "end_line": start}],
                        "evidence_ids": ["ev-1"]
                    }],
                    "evidence_ids": ["ev-1"],
                    "rationale": "parse_amount swallows ValueError and returns None despite BASE docstring Raises: ValueError.",
                    "limitations": [],
                    "missing_inputs": [],
                    "not_applicable_basis": null,
                    "violating_case": "parse_amount(\"abc\") now returns None instead of raising ValueError, causing bill() to fail on None * 2."
                },
                "candidates": [{
                    "category": "DEFECT",
                    "claim": "parse_amount swallows ValueError and returns None, breaking its BASE docstring contract.",
                    "conditions": ["raw is not a valid integer"],
                    "causal_chain": ["except ValueError logs and returns None instead of propagating"],
                    "consequence": "callers expecting int or ValueError receive None",
                    "anchors": [{"ref_id": head_ref, "start_line": start, "end_line": start}],
                    "evidence_ids": ["ev-1"],
                    "obligation_ids": ["ob-1"],
                    "preference_ids": [],
                    "proposed_severity": "MEDIUM",
                    "disproof_question": "Does HEAD document returning None and update bill()?"
                }],
                "context_requests": [],
                "error_path_tests": ["pytest test asserting pytest.raises(ValueError) on parse_amount('abc')"]
            })
        }
        "candidate_verdicts" => {
            let (head_ref, start) = first_ref(request, "HEAD");
            json!({
                "verdicts": [{
                    "candidate_id": "cand-1",
                    "verdict": "CONFIRMED",
                    "category": "DEFECT",
                    "severity": "MEDIUM",
                    "support": "SEMANTIC_ARGUMENT",
                    "title": "parse_amount swallows ValueError",
                    "explanation": "HEAD catches ValueError and returns None while BASE docs require raising ValueError.",
                    "anchors": [{"ref_id": head_ref, "start_line": start, "end_line": start}],
                    "evidence_ids": ["ev-1"],
                    "alternatives_checked": ["checked HEAD docstring and bill() caller"],
                    "suggested_action": "Let ValueError propagate instead of returning None.",
                    "validation_expectation": "Add test_parse_amount_invalid asserting pytest.raises(ValueError) for parse_amount('abc').",
                    "limitations": [],
                    "suggested_change": null,
                    "unverified_external_assumptions": []
                }],
                "context_requests": []
            })
        }
        _ => empty_review_or_discovery(request),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn swallowed_error_with_green_ci_is_caught_with_separate_channels_and_named_test() {
    let base = r#"def parse_amount(raw: str) -> int:
    """Parse amount; raises ValueError on invalid input."""
    return int(raw.strip())
"#;
    let head = r#"import logging

def parse_amount(raw: str) -> int:
    """Parse amount; raises ValueError on invalid input."""
    try:
        return int(raw.strip())
    except ValueError as err:
        logging.warning("bad: %s", err)
        return None
"#;
    let caller =
        "from app.parse import parse_amount\n\ndef bill(x):\n    return parse_amount(x) * 2\n";
    let (_dir, snap) = build_repo(
        &[("app/parse.py", base), ("app/bill.py", caller)],
        &[("app/parse.py", head)],
    );
    let (lint, ci) = green_ci_and_lint(&snap, "app/parse.py");

    SEEN_PROMPTS.with(|p| p.borrow_mut().clear());
    let (_outcome, calls, result, report) = run_engine(&snap, lint, ci, |req| {
        Ok(reply(&swallowed_error_reply(req).to_string()))
    })
    .await;
    assert!(
        calls.contains(&"error_contract_review".to_owned()),
        "{calls:?}"
    );
    assert!(
        calls.contains(&"candidate_verdicts".to_owned()),
        "{calls:?}"
    );
    assert_eq!(result.recommendation, Recommendation::AttentionRequired);
    let ob = result
        .obligations
        .iter()
        .find(|o| o.rule_id == "ERROR-CONTRACT")
        .expect("ERROR-CONTRACT");
    assert_eq!(ob.status, ObligationStatus::Violated);
    assert_eq!(result.findings.len(), 1);
    assert_eq!(result.findings[0].category, FindingCategory::Defect);
    assert_eq!(
        result.findings[0].rule_id.as_deref(),
        Some("ERROR-CONTRACT")
    );
    assert!(
        result.findings[0]
            .validation_expectation
            .contains("pytest.raises(ValueError)")
    );

    // Outgoing prompt keeps lint status, CI status and contract evidence in three separate blocks.
    let prompt = SEEN_PROMPTS.with(|p| {
        p.borrow()
            .iter()
            .find(|(s, _)| s == "error_contract_review")
            .expect("error_contract prompt")
            .1
            .clone()
    });
    assert!(prompt.contains("lint status (pinned linters; separate from contract evidence"));
    assert!(prompt.contains("CI status (imported reports; separate from contract evidence"));
    assert!(prompt.contains("error-handling contract evidence (BASE enclosing function"));
    assert!(prompt.contains("ruff [READY]"));
    assert!(prompt.contains("junit.xml"));
    assert!(prompt.contains("app/bill.py"));

    // Markdown report also renders Lint status, CI status and Contract evidence separately.
    let view = ReportView::from_result(&result, Some(&snap.snapshot));
    let md = render::markdown(&report, &view);
    assert!(md.contains("## Error-handling contracts"), "{md}");
    assert!(md.contains("### Lint status"), "{md}");
    assert!(md.contains("### CI status"), "{md}");
    assert!(md.contains("### Contract evidence"), "{md}");
}

#[tokio::test(flavor = "current_thread")]
async fn intentional_documented_contract_change_is_supported_without_verify_calls() {
    let base = r#"def parse_amount(raw: str) -> int:
    """Parse amount; raises ValueError on invalid input."""
    return int(raw.strip())
"#;
    let head = r#"from typing import Optional

def parse_amount(raw: str) -> Optional[int]:
    """Parse amount; returns None when raw is not a valid integer."""
    try:
        return int(raw.strip())
    except ValueError:
        return None
"#;
    let (_dir, snap) = build_repo(&[("app/parse.py", base)], &[("app/parse.py", head)]);

    let answer = |request: &ModelRequest| -> Result<ModelReply, ProviderError> {
        let body = match request.schema_name.as_str() {
            "error_contract_review" => {
                let (head_ref, line) = first_ref(request, "HEAD");
                json!({
                    "assessment": {
                        "obligation_id": "ob-1",
                        "applicability": "APPLIES",
                        "proposed_status": "SUPPORTED",
                        "criterion_results": [{
                            "criterion_id": "c-1",
                            "status": "MET",
                            "anchors": [{"ref_id": head_ref, "start_line": line, "end_line": line}],
                            "evidence_ids": ["ev-1"]
                        }],
                        "evidence_ids": ["ev-1"],
                        "rationale": "Docstring and return type explicitly document returning None on ValueError.",
                        "limitations": [],
                        "missing_inputs": [],
                        "not_applicable_basis": null,
                        "violating_case": null
                    },
                    "candidates": [],
                    "context_requests": [],
                    "error_path_tests": []
                })
            }
            _ => empty_review_or_discovery(request),
        };
        Ok(reply(&body.to_string()))
    };

    let (_outcome, calls, result, _report) =
        run_engine(&snap, Vec::new(), Vec::new(), answer).await;
    assert!(
        calls.contains(&"error_contract_review".to_owned()),
        "{calls:?}"
    );
    assert!(
        !calls.contains(&"candidate_verdicts".to_owned()),
        "intentional documented change produces 0 candidates and 0 verify calls: {calls:?}"
    );
    let ob = result
        .obligations
        .iter()
        .find(|o| o.rule_id == "ERROR-CONTRACT")
        .expect("ERROR-CONTRACT");
    assert_eq!(ob.status, ObligationStatus::Supported);
    assert_eq!(result.findings.len(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn unavailable_lsp_and_missing_evidence_names_specific_error_path_test() {
    let base = "def parse_amount(raw):\n    return int(raw)\n";
    let head = "def parse_amount(raw):\n    try:\n        return int(raw)\n    except ValueError:\n        return 0\n";
    let (_dir, snap) = build_repo(&[("app/parse.py", base)], &[("app/parse.py", head)]);

    let answer = |request: &ModelRequest| -> Result<ModelReply, ProviderError> {
        let body = match request.schema_name.as_str() {
            "error_contract_review" => json!({
                "assessment": {
                    "obligation_id": "ob-1",
                    "applicability": "APPLIES",
                    "proposed_status": "UNKNOWN",
                    "criterion_results": [{
                        "criterion_id": "c-1",
                        "status": "UNKNOWN",
                        "anchors": [],
                        "evidence_ids": []
                    }],
                    "evidence_ids": [],
                    "rationale": "No base docstring and LSP is unavailable so callers outside the diff are unverified.",
                    "limitations": ["LSP unavailable"],
                    "missing_inputs": ["callers of parse_amount outside the diff"],
                    "not_applicable_basis": null,
                    "violating_case": null
                },
                "candidates": [],
                "context_requests": [],
                "error_path_tests": []
            }),
            _ => empty_review_or_discovery(request),
        };
        Ok(reply(&body.to_string()))
    };

    let (_outcome, _calls, result, _report) =
        run_engine(&snap, Vec::new(), Vec::new(), answer).await;
    let ob = result
        .obligations
        .iter()
        .find(|o| o.rule_id == "ERROR-CONTRACT")
        .expect("ERROR-CONTRACT");
    match &ob.status {
        ObligationStatus::Unknown {
            next_evidence_needed,
            ..
        } => {
            assert!(
                next_evidence_needed.contains("parse_amount")
                    && next_evidence_needed.contains("pytest.raises"),
                "engine fills deterministic concrete error-path test when model omits error_path_tests: {next_evidence_needed}"
            );
        }
        other => panic!("expected Unknown, got {other:?}"),
    }
    assert_eq!(result.recommendation, Recommendation::NeedsEvidence);
}

#[tokio::test(flavor = "current_thread")]
async fn unrelated_change_runs_zero_error_contract_calls_and_head_cannot_disable_policy() {
    // 1. Unrelated change -> zero error_contract_review calls.
    let (_dir, snap) = build_repo(
        &[(
            "src/math.rs",
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
        )],
        &[(
            "src/math.rs",
            "pub fn add(a: i32, b: i32) -> i32 { a.saturating_add(b) }\n",
        )],
    );
    let answer = |request: &ModelRequest| -> Result<ModelReply, ProviderError> {
        Ok(reply(&empty_review_or_discovery(request).to_string()))
    };
    let (_outcome, calls, result, report) = run_engine(&snap, Vec::new(), Vec::new(), answer).await;
    assert!(
        !calls.contains(&"error_contract_review".to_owned()),
        "{calls:?}"
    );
    assert!(report.error_contract_facts.is_none());
    assert!(
        result
            .obligations
            .iter()
            .all(|o| o.rule_id != "ERROR-CONTRACT")
    );

    // 2. PR attempt to disable `error_contracts.enabled: false` on HEAD is ignored; target_tip rules.
    let (_dir2, snap2) = build_repo(
        &[
            (
                ".sych/config.yaml",
                "schema_version: 1\nerror_contracts:\n  enabled: true\n",
            ),
            ("app/parse.py", "def parse(x):\n    return int(x)\n"),
        ],
        &[
            (
                ".sych/config.yaml",
                "schema_version: 1\nerror_contracts:\n  enabled: false\n",
            ),
            (
                "app/parse.py",
                "def parse(x):\n    try:\n        return int(x)\n    except ValueError:\n        return None\n",
            ),
        ],
    );
    let (_outcome2, calls2, result2, report2) = run_engine(
        &snap2,
        Vec::new(),
        Vec::new(),
        |request| {
            let body = if request.schema_name == "error_contract_review" {
                json!({
                    "assessment": {
                        "obligation_id": "ob-1",
                        "applicability": "APPLIES",
                        "proposed_status": "UNKNOWN",
                        "criterion_results": [{"criterion_id": "c-1", "status": "UNKNOWN", "anchors": [], "evidence_ids": []}],
                        "evidence_ids": [],
                        "rationale": "unsettled",
                        "limitations": [],
                        "missing_inputs": [],
                        "not_applicable_basis": null,
                        "violating_case": null
                    },
                    "candidates": [],
                    "context_requests": [],
                    "error_path_tests": []
                })
            } else {
                empty_review_or_discovery(request)
            };
            Ok(reply(&body.to_string()))
        },
    )
    .await;
    assert!(
        calls2.contains(&"error_contract_review".to_owned()),
        "HEAD config cannot disable target_tip error_contracts: {calls2:?}"
    );
    assert!(report2.error_contract_facts.is_some());
    assert!(
        result2
            .obligations
            .iter()
            .any(|o| o.rule_id == "ERROR-CONTRACT")
    );
}
