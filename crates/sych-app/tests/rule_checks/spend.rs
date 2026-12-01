//! Live loopback `OpenRouter` tests proving `check:` rules make zero model calls while
//! prompt-evaluated rules record per-rule spend in `usage_summary.by_rule`.

use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{Value, json};
use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_core::lineage::{Decision, Prior, decide};
use sych_core::{Coverage, ObligationStatus, ReviewResult, RunFacts, decode};
use tempfile::TempDir;

use crate::{ROOT, git, init_store, make_repo, run_fake_review, sych};

const CHECK_ONLY_RULES: &str = r#"
schema_version: 1
rules:
  - id: CHECK-INV
    version: 1
    title: Deterministic blank line invariant
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: rust
    statement: Blank line after if.
    applies_to: { paths: ["src/**"] }
    check: { kind: syntax, rule: blank_line_after_if }
  - id: CHECK-PREF
    version: 1
    title: Deterministic blank line preference
    kind: preference
    required: false
    severity_on_violation: low
    owner: rust
    statement: Blank line after if.
    applies_to: { paths: ["src/**"] }
    check: { kind: syntax, rule: blank_line_after_if }
"#;

pub(super) struct LoopbackOpenRouter {
    pub(super) endpoint: String,
    seen: Arc<Mutex<Vec<(String, String)>>>,
}

fn read_http_post(socket: &mut TcpStream) -> Option<Value> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    let body = loop {
        match socket.read(&mut buf) {
            Ok(0) | Err(_) => return None,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
        }
        if let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&raw[..end]).to_ascii_lowercase();
            let length = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if let Some(slice) = raw.get(end + 4..end + 4 + length) {
                break slice.to_vec();
            }
        }
    };
    if !raw.starts_with(b"POST ") {
        let _ = socket.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n");
        return None;
    }

    Some(serde_json::from_slice::<Value>(&body).unwrap_or_default())
}

fn sse_reply_for(schema: &str, user_prompt: &str) -> String {
    let (ref_id, line) = user_prompt
        .lines()
        .filter_map(|l| l.strip_prefix("<<<DATA "))
        .find_map(|l| {
            let mut words = l.split(' ').skip(1);
            let (id, side, place) = (words.next()?, words.next()?, words.next()?);
            let start: u32 = place.rsplit_once(':')?.1.split('-').next()?.parse().ok()?;
            (id.starts_with("ref-") && side == "HEAD").then(|| (id.to_owned(), start))
        })
        .unwrap_or_else(|| ("ref-1".into(), 1));
    let assessment = json!({
        "obligation_id": "ob-1",
        "applicability": "APPLIES",
        "proposed_status": "SUPPORTED",
        "criterion_results": [{
            "criterion_id": "c-1",
            "status": "MET",
            "anchors": [{"ref_id": ref_id, "start_line": line, "end_line": line}],
            "evidence_ids": []
        }],
        "evidence_ids": ["ev-1"],
        "rationale": "checked",
        "limitations": [],
        "missing_inputs": [],
        "not_applicable_basis": null,
        "violating_case": null
    });
    let payload = match schema {
        "obligation_assessment" => assessment,
        "review" => json!({
            "assessments": [assessment],
            "candidates": [],
            "context_requests": [],
            "unresolved_questions": []
        }),
        "candidate_verdicts" => json!({"verdicts": [], "context_requests": []}),
        _ => json!({"candidates": [], "context_requests": [], "unresolved_questions": []}),
    };
    let chunk = json!({
        "id": "gen-rule-spend",
        "model": "deepseek/deepseek-v4.1-flash-20261001",
        "provider": "DeepSeek",
        "choices": [{ "finish_reason": "stop", "delta": { "content": payload.to_string() } }],
        "usage": { "prompt_tokens": 120, "completion_tokens": 30, "cost": 0.00002 }
    });
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

impl LoopbackOpenRouter {
    pub(super) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let endpoint = format!("http://{}/api/v1", listener.local_addr().expect("addr"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_bg = Arc::clone(&seen);
        thread::spawn(move || {
            for mut socket in listener.incoming().flatten() {
                let Some(request) = read_http_post(&mut socket) else {
                    continue;
                };
                let schema = request["response_format"]["json_schema"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let user_prompt = request["messages"]
                    .as_array()
                    .and_then(|msgs| msgs.get(1))
                    .and_then(|m| m["content"].as_str())
                    .unwrap_or_default()
                    .to_owned();
                seen_bg
                    .lock()
                    .expect("seen")
                    .push((schema.clone(), user_prompt.clone()));
                let sse = sse_reply_for(&schema, &user_prompt);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                    sse.len()
                );
                let _ = socket.write_all(resp.as_bytes());
            }
        });
        Self { endpoint, seen }
    }

    pub(super) fn calls(&self) -> Vec<(String, String)> {
        self.seen.lock().expect("seen").clone()
    }
}

pub(super) fn setup_live_store(endpoint: &str) -> (TempDir, String, String) {
    let store = init_store();
    let prices = Path::new(ROOT).join("examples/personal/config/prices.json");
    let server_yaml = fs::read_to_string(Path::new(ROOT).join("examples/personal/sych.yaml"))
        .expect("sych.yaml")
        .replace("https://openrouter.ai/api/v1", endpoint)
        .replace(
            "\"config/prices.json\"",
            &format!("\"{}\"", prices.display()),
        );
    let cfg_path = store.path().join("sych.yaml");
    fs::write(&cfg_path, server_yaml).expect("write sych.yaml");
    let db_url = format!(
        "sqlite://{}",
        store.path().join(".sych-data/live.sqlite").display()
    );
    let cfg_str = cfg_path.to_str().expect("utf8").to_owned();
    let mig = sych(
        store.path(),
        &[("SYCH_DATABASE_URL", &db_url)],
        &["db", "migrate", "--config", &cfg_str],
    );
    assert!(
        mig.status.success(),
        "{}",
        String::from_utf8_lossy(&mig.stderr)
    );
    (store, cfg_str, db_url)
}

#[test]
fn check_only_rules_make_zero_model_calls_on_configured_route() {
    let model = LoopbackOpenRouter::start();
    let (store, cfg_str, db_url) = setup_live_store(&model.endpoint);
    let repo = make_repo(
        "schema_version: 1\nreview:\n  profiles: [project_rules]\n",
        CHECK_ONLY_RULES,
        None,
        &[("src/lib.rs", "pub fn f() {}\n")],
        &[(
            "src/lib.rs",
            "pub fn f(x: i32) -> i32 {\n    if x > 0 {\n        return x;\n    }\n    0\n}\n",
        )],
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
    assert_eq!(model.calls(), Vec::new());
    assert_eq!(res.obligations[0].status, ObligationStatus::Violated);
    assert_eq!(res.usage_summary.by_rule, Vec::new());
}

#[test]
fn mixed_rules_omit_checks_from_prompts_and_attribute_per_rule_spend() {
    let model = LoopbackOpenRouter::start();
    let (store, cfg_str, db_url) = setup_live_store(&model.endpoint);
    let mixed_rules = format!(
        "{CHECK_ONLY_RULES}\n  - id: PROMPT-INV\n    version: 1\n    title: Return non-negative numbers\n    kind: invariant\n    required: true\n    severity_on_violation: high\n    owner: domain\n    statement: f(x) returns a non-negative integer.\n    applies_to: {{ paths: [\"src/**\"] }}\n  - id: PROMPT-PREF\n    version: 1\n    title: Prefer descriptive parameter names\n    kind: preference\n    required: false\n    severity_on_violation: low\n    owner: domain\n    statement: Name domain inputs descriptively.\n    applies_to: {{ paths: [\"src/**\"] }}\n"
    );
    let repo = make_repo(
        "schema_version: 1\nreview:\n  profiles: [project_rules, correctness]\n",
        &mixed_rules,
        None,
        &[("src/lib.rs", "pub fn f() {}\n")],
        &[(
            "src/lib.rs",
            "pub fn f(x: i32) -> i32 {\n    if x > 0 {\n        return x;\n    }\n\n    0\n}\n",
        )],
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
    assert!(!calls.is_empty(), "expected prompt calls: {calls:?}");
    for (schema, prompt) in &calls {
        assert!(
            !prompt.contains("CHECK-INV") && !prompt.contains("CHECK-PREF"),
            "{schema}: {prompt}"
        );
    }

    assert_eq!(
        res.obligations
            .iter()
            .find(|o| o.rule_id == "CHECK-INV")
            .expect("CHECK-INV")
            .status,
        ObligationStatus::Supported
    );
    assert_eq!(
        res.obligations
            .iter()
            .find(|o| o.rule_id == "PROMPT-INV")
            .expect("PROMPT-INV")
            .status,
        ObligationStatus::Supported
    );
    let rule_ids: Vec<&str> = res
        .usage_summary
        .by_rule
        .iter()
        .map(|r| r.rule_id.as_str())
        .collect();
    assert!(rule_ids.contains(&"PROMPT-INV") && rule_ids.contains(&"PROMPT-PREF"));
    assert!(!rule_ids.contains(&"CHECK-INV") && !rule_ids.contains(&"CHECK-PREF"));
    let total_known: u64 = res
        .usage_summary
        .by_rule
        .iter()
        .map(|r| r.cost.known.0)
        .sum();
    assert!(total_known >= 20, "{:?}", res.usage_summary.by_rule);
}

#[test]
fn scip_rules_never_silently_report_supported_when_scip_is_off_in_cli() {
    let store = init_store();
    let rules_yaml = r#"
schema_version: 1
rules:
  - id: ARCH-EDGE
    version: 1
    title: No forbidden edges
    kind: invariant
    required: true
    severity_on_violation: high
    owner: arch
    statement: src must not depend on internal.
    applies_to: { paths: ["src/**"] }
    check: { kind: forbid_edge, from: ["src/**"], to: ["internal/**"] }
  - id: SYM-CLEAN-NO-SCIP
    version: 1
    title: No env::var
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: sec
    statement: No std::env::var.
    applies_to: { paths: ["src/**"] }
    check: { kind: forbid_symbol, languages: [rust], symbols: ["std::env::var"] }
  - id: SYM-VIOLATED-AST
    version: 1
    title: No std::process::Command
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: No std::process::Command.
    applies_to: { paths: ["src/**"] }
    check: { kind: forbid_symbol, languages: [rust], symbols: ["std::process::Command"] }
"#;
    let repo = make_repo(
        "schema_version: 1\nreview:\n  profiles: [project_rules]\n",
        rules_yaml,
        None,
        &[("src/lib.rs", "pub fn f() {}\n")],
        &[(
            "src/lib.rs",
            "use std::process::Command as Proc;\n\npub fn f() {\n    let _ = Proc::new(\"ls\");\n}\n",
        )],
    );
    let (_, result) = run_fake_review(store.path(), repo.path(), &[]);
    let status = |id: &str| {
        &result
            .obligations
            .iter()
            .find(|o| o.rule_id == id)
            .expect(id)
            .status
    };
    assert!(matches!(
        status("ARCH-EDGE"),
        ObligationStatus::Unknown { reason_code, .. } if reason_code == "SCIP_INDEX_UNAVAILABLE"
    ));
    assert!(matches!(
        status("SYM-CLEAN-NO-SCIP"),
        ObligationStatus::Unknown { reason_code, .. } if reason_code == "SCIP_INDEX_UNAVAILABLE"
    ));
    assert_eq!(status("SYM-VIOLATED-AST"), &ObligationStatus::Violated);
}

#[test]
fn large_check_only_file_keeps_complete_coverage_on_live_route() {
    let model = LoopbackOpenRouter::start();
    let (store, cfg_str, db_url) = setup_live_store(&model.endpoint);

    let mut big_body =
        String::from("pub fn big(x: i32) -> i32 {\n    if x < 0 {\n        return 0;\n    }\n\n");
    for i in 0..145 {
        let _ = writeln!(
            big_body,
            "    let step_{i:03} = x.wrapping_add({i}) /* padding_to_exceed_16kb_initial_tokens_per_unit_0123456789abcdef0123456789abcdef0123456789abcdef */;"
        );
    }
    big_body.push_str("    x\n}\n");
    assert!(big_body.len() > 20_000);

    let repo = make_repo(
        "schema_version: 1\nreview:\n  profiles: [project_rules]\n",
        CHECK_ONLY_RULES,
        None,
        &[("src/lib.rs", "pub fn big() {}\n")],
        &[("src/lib.rs", &big_body)],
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
            "--exit-policy",
            "strict",
            "--format",
            "json",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rep: Value = serde_json::from_slice(&out.stdout).expect("report");
    let res: ReviewResult = decode(&rep["review_result"].to_string()).expect("decode");
    assert_eq!(model.calls(), Vec::new());
    assert_eq!(res.coverage, Coverage::CompleteForScope);
    assert_eq!(res.obligations[0].status, ObligationStatus::Supported);
    assert!(
        !res.unresolved_questions
            .iter()
            .any(|q| q.contains("UNSHOWN_CHANGE")),
        "{:?}",
        res.unresolved_questions
    );
}

#[test]
fn preference_check_parse_error_keeps_prior_finding_open_in_lineage() {
    let store = init_store();
    let pref_only = "schema_version: 1\nrules:\n  - id: ARCH-PREF-IF\n    version: 1\n    title: Blank line after if\n    kind: preference\n    required: false\n    severity_on_violation: low\n    owner: arch\n    statement: Blank line after if.\n    applies_to: { paths: [\"src/**\"] }\n    check: { kind: syntax, rule: blank_line_after_if }\n";
    let pref_repo = make_repo(
        "schema_version: 1\nreview:\n  profiles: [project_rules]\n",
        pref_only,
        None,
        &[("src/lib.rs", "pub fn f() {}\n")],
        &[(
            "src/lib.rs",
            "pub fn f(x: i32) -> i32 {\n    if x > 0 {\n        return x;\n    }\n    0\n}\n",
        )],
    );
    let (_, r1) = run_fake_review(store.path(), pref_repo.path(), &[]);
    let f1 = &r1.findings[0];
    let prior = vec![Prior {
        fingerprint: f1.fingerprint.to_string(),
        category: f1.category,
        rule_id: f1.rule_id.clone(),
        path: Some("src/lib.rs".into()),
    }];

    fs::write(pref_repo.path().join("src/lib.rs"), "pub fn broken( {\n").expect("write");
    git(pref_repo.path(), &["add", "-A"]);
    git(pref_repo.path(), &["commit", "-q", "-m", "broken"]);
    let snap2 = LocalSnapshot::capture(&SnapshotRequest {
        repo: pref_repo.path(),
        base: "target",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snap2");
    let (_, r2) = run_fake_review(store.path(), pref_repo.path(), &[]);
    assert_eq!(r2.coverage, Coverage::CompleteForScope);
    assert!(matches!(
        decide(&prior, &r2, &snap2.manifest, &RunFacts::default()).as_slice(),
        [(_, Decision::Open { reason })] if reason == "the preference check could not evaluate the new snapshot"
    ));
}
