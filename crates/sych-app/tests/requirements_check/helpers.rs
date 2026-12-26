//! Shared git-fixture and scripted-provider helpers for `tests/requirements_check.rs`.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use serde_json::{Value, json};
use sych_app::args::{Comparison, Switch};
use sych_app::quality::scripted_provider::{ProviderScript, ScriptRule, ScriptedProvider};
use sych_app::review::{self, Parent, Request};
use sych_app::{render, storage};
use sych_core::{RoutingBudget, SchemaVersion};
use sych_storage::{Database, Storage, StoreConfig};
use tempfile::TempDir;

pub(crate) fn init_repo(
    base_files: &[(&str, &str)],
    head_files: &[(&str, &str)],
) -> (TempDir, String, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(dir.path())
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    git(&["init", "-b", "main"]);
    for (rel, content) in base_files {
        let path = dir.path().join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }

        fs::write(&path, content).expect("write base");
    }
    git(&["add", "-A"]);
    git(&["commit", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);

    git(&["checkout", "-b", "feat/task-req"]);
    for (rel, content) in head_files {
        let path = dir.path().join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }

        fs::write(&path, content).expect("write head");
    }
    git(&["add", "-A"]);
    git(&["commit", "-m", "implement task"]);
    let head = git(&["rev-parse", "HEAD"]);
    (dir, base, head)
}

pub(crate) fn store_in(dir: &Path) -> StoreConfig {
    let store = StoreConfig {
        database: Database::Sqlite(dir.join("sych.db")),
        artifacts: dir.join("artifacts"),
    };
    storage::block_on(Storage::migrate(&store))
        .expect("runtime")
        .expect("migrate");
    store
}

pub(crate) fn empty_discovery_rule() -> ScriptRule {
    ScriptRule {
        schema_name: "discovery".into(),
        all_prompt_contains: Vec::new(),
        any_prompt_contains: Vec::new(),
        none_prompt_contains: Vec::new(),
        call_index: None,
        reply_json: Some(json!({
            "candidates": [],
            "context_requests": [],
            "unresolved_questions": []
        })),
        error: None,
        input_tokens: 100,
        output_tokens: 40,
        reported_cost_micro_usd: Some(100),
    }
}

pub(crate) fn req_rule(all_contains: &[&str], none_contains: &[&str], reply: Value) -> ScriptRule {
    ScriptRule {
        schema_name: "requirements_check".into(),
        all_prompt_contains: all_contains.iter().map(|s| (*s).to_owned()).collect(),
        any_prompt_contains: Vec::new(),
        none_prompt_contains: none_contains.iter().map(|s| (*s).to_owned()).collect(),
        call_index: None,
        reply_json: Some(reply),
        error: None,
        input_tokens: 130,
        output_tokens: 80,
        reported_cost_micro_usd: Some(160),
    }
}

pub(crate) fn scripted(model: &str, rules: Vec<ScriptRule>) -> Arc<ScriptedProvider> {
    Arc::new(ScriptedProvider::new(ProviderScript {
        schema_version: SchemaVersion,
        model_name: Some(model.into()),
        rules,
    }))
}

pub(crate) struct RunOpts<'a> {
    pub(crate) repo: &'a Path,
    pub(crate) store: StoreConfig,
    pub(crate) base: &'a str,
    pub(crate) head: &'a str,
    pub(crate) req_file: Option<&'a Path>,
    pub(crate) provider: Option<Arc<ScriptedProvider>>,
    pub(crate) parent: Parent,
    pub(crate) max_attempts: Option<u32>,
}

pub(crate) fn run_review(opts: RunOpts<'_>) -> render::Report {
    let mut req = Request::new(
        Comparison {
            repo: opts.repo.to_path_buf(),
            base: opts.base.to_owned(),
            head: opts.head.to_owned(),
            diff_base: None,
            fork: false,
        },
        None,
    );
    req.semantic = Switch::Off;
    req.requirements_file = opts.req_file.map(Path::to_path_buf);
    req.scripted_provider = opts.provider;
    req.parent = opts.parent;
    req.risk_audit = false;
    req.verify = false;
    if let Some(cap) = opts.max_attempts {
        req.budget_override = Some(RoutingBudget {
            max_attempts: Some(cap),
            ..RoutingBudget::default()
        });
    }

    review::run_with_candidates(&req, Some(opts.store))
        .expect("review succeeds")
        .report
}

pub(crate) fn four_row_reply() -> Value {
    json!({
        "items": [
            {
                "criterion_id": "REQ-1",
                "status": "MET",
                "rationale": "accept_qty enforces qty <= 10 on HEAD.",
                "anchors": [{"ref_id": "ref-1", "start_line": 1, "end_line": 3}],
                "evidence_ids": [],
                "remaining_question": null,
                "manual_reason": null
            },
            {
                "criterion_id": "REQ-2",
                "status": "PARTIAL",
                "rationale": "Bounds check exists, but returns bool instead of structured error.",
                "anchors": [{"ref_id": "ref-1", "start_line": 1, "end_line": 3}],
                "evidence_ids": [],
                "remaining_question": "Does a caller wrap false into a structured error?",
                "manual_reason": null
            },
            {
                "criterion_id": "REQ-3",
                "status": "MISSING",
                "rationale": "No order_rejected metric emission appears in accept_qty.",
                "anchors": [{"ref_id": "ref-1", "start_line": 1, "end_line": 3}],
                "evidence_ids": [],
                "remaining_question": null,
                "manual_reason": null
            },
            {
                "criterion_id": "REQ-4",
                "status": "CHECK_MANUALLY",
                "rationale": "Visual alignment requires browser/mobile inspection.",
                "anchors": [],
                "evidence_ids": [],
                "remaining_question": "Confirm banner alignment on 375px viewport.",
                "manual_reason": "MANUAL_UI_VERIFICATION"
            }
        ],
        "context_requests": []
    })
}

pub(crate) fn broker_round1_reply() -> Value {
    json!({
        "items": [
            {
                "criterion_id": "REQ-1",
                "status": "CHECK_MANUALLY",
                "rationale": "Need to inspect unchanged enforce_qty_bounds implementation.",
                "anchors": [],
                "evidence_ids": [],
                "remaining_question": "Does enforce_qty_bounds enforce 1..=10?",
                "manual_reason": "NEEDS_HELPER_LOOKUP"
            },
            {
                "criterion_id": "REQ-2",
                "status": "MET",
                "rationale": "Fabricated audit event claim.",
                "anchors": [{"ref_id": "ref-99", "start_line": 1, "end_line": 2}],
                "evidence_ids": [],
                "remaining_question": null,
                "manual_reason": null
            }
        ],
        "context_requests": [{
            "question": "Where is enforce_qty_bounds implemented on HEAD?",
            "operation": {
                "op": "search_source",
                "side": "HEAD",
                "query": "fn enforce_qty_bounds"
            }
        }]
    })
}

pub(crate) fn broker_round2_reply() -> Value {
    json!({
        "items": [{
            "criterion_id": "REQ-1",
            "status": "MET",
            "rationale": "Unchanged helper src/validator.rs enforces qty > 0 && qty <= 10.",
            "anchors": [{"ref_id": "ref-3", "start_line": 1, "end_line": 3}],
            "evidence_ids": [],
            "remaining_question": null,
            "manual_reason": null
        }],
        "context_requests": []
    })
}

pub(crate) fn unstated_reply() -> Value {
    json!({
        "items": [
            {
                "criterion_id": "REQ-1",
                "status": "MET",
                "rationale": "f() returns 2.",
                "anchors": [{"ref_id": "ref-1", "start_line": 1, "end_line": 1}],
                "evidence_ids": [],
                "remaining_question": null,
                "manual_reason": null
            },
            {
                "criterion_id": "REQ-99",
                "status": "MISSING",
                "rationale": "Unstated bonus requirement.",
                "anchors": [],
                "evidence_ids": [],
                "remaining_question": null,
                "manual_reason": null
            }
        ],
        "context_requests": []
    })
}

pub(crate) fn limit_met_reply() -> Value {
    json!({
        "items": [{
            "criterion_id": "REQ-1",
            "status": "MET",
            "rationale": "limit() returns 10 on HEAD.",
            "anchors": [{"ref_id": "ref-1", "start_line": 1, "end_line": 1}],
            "evidence_ids": [],
            "remaining_question": null,
            "manual_reason": null
        }],
        "context_requests": []
    })
}
