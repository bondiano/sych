//! Regression tests for Round 8 `DiscoveryScope::PromptRulesOnly` (`profiles: [project_rules]`):
//! 1. `Engine::discovery_batches` skips packets carrying no prompt rules so adjacent `check:`-only
//!    units are never merged into prompt-rule batches (nor charged to prompt rules), and
//!    `batches.len() - reviews.len()` never reserves attempts for skipped batches under tight caps.
//! 2. `Session::packets` restricts `Limits::fit_run` to model-used packets so large `check:`-only
//!    packets do not compress prompt-rule packet budgets.

use std::fmt::Write as _;
use std::fs;

use serde_json::Value;
use sych_core::broker::EvidencePacket;
use sych_core::{Coverage, ExecutionOutcome, ObligationStatus, ReviewResult, decode};

use super::spend::{LoopbackOpenRouter, setup_live_store};
use crate::{make_repo, sych};

const MIXED_SCOPE_RULES: &str = r#"
schema_version: 1
rules:
  - id: CHECK-ONLY
    version: 1
    title: Deterministic blank line invariant on check_only
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: rust
    statement: Blank line after if.
    applies_to: { paths: ["check_only/**"] }
    check: { kind: syntax, rule: blank_line_after_if }
  - id: PROMPT-A
    version: 1
    title: Prompt rule A
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: domain
    statement: Function a returns a positive integer.
    applies_to: { paths: ["prompt/a.rs"] }
  - id: PROMPT-B
    version: 1
    title: Prompt rule B
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: domain
    statement: Function b returns a positive integer.
    applies_to: { paths: ["prompt/b.rs"] }
"#;

#[test]
fn check_only_packets_neither_merge_into_prompt_batches_nor_starve_tight_attempts() {
    let model = LoopbackOpenRouter::start();
    let (store, cfg_str, db_url) = setup_live_store(&model.endpoint);
    let patched = fs::read_to_string(&cfg_str)
        .expect("read sych.yaml")
        .replace(
            "reasoning_effort: low",
            "reasoning_effort: low\n      max_units_per_call: 1",
        )
        .replace("max_attempts: 12", "max_attempts: 3");
    fs::write(&cfg_str, patched).expect("write patched sych.yaml");

    let repo = make_repo(
        "schema_version: 1\nreview:\n  profiles: [project_rules]\n",
        MIXED_SCOPE_RULES,
        None,
        &[
            ("check_only/c1.rs", "pub fn c1() {}\n"),
            ("check_only/c2.rs", "pub fn c2() {}\n"),
            ("prompt/a.rs", "pub fn a() -> i32 { 0 }\n"),
            ("prompt/b.rs", "pub fn b() -> i32 { 0 }\n"),
        ],
        &[
            (
                "check_only/c1.rs",
                "pub fn c1(x: i32) -> i32 {\n    if x > 0 {\n        return x;\n    }\n\n    1\n}\n",
            ),
            (
                "check_only/c2.rs",
                "pub fn c2(x: i32) -> i32 {\n    if x > 0 {\n        return x;\n    }\n\n    2\n}\n",
            ),
            ("prompt/a.rs", "pub fn a() -> i32 { 1 }\n"),
            ("prompt/b.rs", "pub fn b() -> i32 { 2 }\n"),
        ],
    );

    let out = sych(
        store.path(),
        &[
            ("SYCH_DATABASE_URL", &db_url),
            (
                "SYCH_OPENROUTER_API_KEY",
                "sk-or-v1-test-key-0123456789abcdef",
            ),
        ],
        &[
            "review",
            "--config",
            &cfg_str,
            "--repo",
            repo.path().to_str().expect("utf8"),
            "--base",
            "target",
            "--head",
            "HEAD",
            "--models",
            "cheap_api",
            "--semantic",
            "off",
            "--format",
            "json",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let rep: Value = serde_json::from_slice(&out.stdout).expect("report");
    let res: ReviewResult = decode(&rep["review_result"].to_string()).expect("decode");
    let calls = model.calls();
    assert!(!calls.is_empty(), "expected prompt calls");
    for (schema, prompt) in &calls {
        assert!(
            !prompt.contains("HEAD check_only/"),
            "check-only file span leaked into {schema} prompt:\n{prompt}"
        );
    }

    assert_eq!(res.execution_outcome, ExecutionOutcome::PlanExecuted);
    assert_eq!(res.coverage, Coverage::CompleteForScope);
    for id in ["CHECK-ONLY", "PROMPT-A", "PROMPT-B"] {
        assert_eq!(
            res.obligations
                .iter()
                .find(|o| o.rule_id == id)
                .expect(id)
                .status,
            ObligationStatus::Supported,
            "{id} failed under tight attempts: {:?}",
            res.unresolved_questions
        );
    }
}

#[test]
fn fit_run_ignores_non_model_packets_under_project_rules() {
    let model = LoopbackOpenRouter::start();
    let (store, cfg_str, db_url) = setup_live_store(&model.endpoint);
    let patched = fs::read_to_string(&cfg_str)
        .expect("read sych.yaml")
        .replace("max_input_tokens: 512000", "max_input_tokens: 4000");
    fs::write(&cfg_str, patched).expect("write patched sych.yaml");

    let mut big_check =
        String::from("pub fn big(x: i32) -> i32 {\n    if x < 0 {\n        return 0;\n    }\n\n");
    for i in 0..120 {
        let _ = writeln!(
            big_check,
            "    let v_{i:03} = x.wrapping_add({i}) /* padding_0123456789abcdef0123456789abcdef0123456789abcdef */;"
        );
    }
    big_check.push_str("    x\n}\n");

    let repo = make_repo(
        "schema_version: 1\nreview:\n  profiles: [project_rules]\ncontext:\n  initial_tokens_per_unit: 1600\n  max_tokens_per_request: 3200\n",
        MIXED_SCOPE_RULES,
        None,
        &[
            ("check_only/big1.rs", "pub fn big() {}\n"),
            ("check_only/big2.rs", "pub fn big() {}\n"),
            ("check_only/small.rs", "pub fn s() {}\n"),
            ("prompt/a.rs", "pub fn a() -> i32 { 0 }\n"),
        ],
        &[
            ("check_only/big1.rs", &big_check),
            ("check_only/big2.rs", &big_check),
            (
                "check_only/small.rs",
                "pub fn s(x: i32) -> i32 {\n    if x > 0 {\n        return x;\n    }\n\n    0\n}\n",
            ),
            ("prompt/a.rs", "pub fn a() -> i32 { 1 }\n"),
        ],
    );

    let out = sych(
        store.path(),
        &[
            ("SYCH_DATABASE_URL", &db_url),
            (
                "SYCH_OPENROUTER_API_KEY",
                "sk-or-v1-test-key-0123456789abcdef",
            ),
        ],
        &[
            "review",
            "--config",
            &cfg_str,
            "--repo",
            repo.path().to_str().expect("utf8"),
            "--base",
            "target",
            "--head",
            "HEAD",
            "--models",
            "cheap_api",
            "--semantic",
            "off",
            "--format",
            "json",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let rep: Value = serde_json::from_slice(&out.stdout).expect("report");
    for (schema, prompt) in model.calls() {
        assert!(
            !prompt.contains("HEAD check_only/"),
            "adjacent check-only packet merged into {schema} batch:\n{prompt}"
        );
    }
    let packets: Vec<EvidencePacket> =
        serde_json::from_value(rep["context_packets"].clone()).expect("packets");
    let prompt_verif = packets
        .iter()
        .find(|p| p.request.obligation_id.is_some())
        .expect("prompt verification packet");
    assert_eq!(
        prompt_verif.request.remaining_budget, 1600,
        "non-model check_only packets must not shrink prompt packet budget via fit_run"
    );
}
