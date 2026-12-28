//! Shared git, scripted-provider, and prior-revision fixtures for `#364` integration tests.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use serde_json::{Value, json};
use sych_app::args::{Comparison, Switch};
use sych_app::quality::scripted_provider::{ProviderScript, ScriptRule, ScriptedProvider};
use sych_app::review::{self, Request};
use sych_app::{render, storage};
use sych_core::analysis::{PriorFindingSummary, PriorRevisionContext};
use sych_core::{FindingCategory, FindingId, RunId, SchemaVersion, sha256};
use sych_storage::{Database, Storage, StoreConfig};
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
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
}

pub(crate) fn init_repo(
    base_files: &[(&str, &str)],
    head_files: &[(&str, &str)],
) -> (TempDir, String, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-b", "main"]);
    for (rel, content) in base_files {
        let p = dir.path().join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }

        fs::write(p, content).expect("write base");
    }
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "base"]);
    let base = git(dir.path(), &["rev-parse", "HEAD"]);

    git(dir.path(), &["checkout", "-q", "-b", "feat/rev2"]);
    for (rel, content) in head_files {
        let p = dir.path().join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }

        fs::write(p, content).expect("write head");
    }
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "apply rev1 advice"]);
    let head = git(dir.path(), &["rev-parse", "HEAD"]);
    (dir, base, head)
}

fn store_in(dir: &Path) -> StoreConfig {
    let store = StoreConfig {
        database: Database::Sqlite(dir.join("sych.db")),
        artifacts: dir.join("artifacts"),
    };
    storage::block_on(Storage::migrate(&store))
        .expect("runtime")
        .expect("migrate");
    store
}

pub(crate) fn rule(schema_name: &str, all_contains: &[&str], reply: Value) -> ScriptRule {
    ScriptRule {
        schema_name: schema_name.into(),
        all_prompt_contains: all_contains.iter().map(|s| (*s).to_owned()).collect(),
        any_prompt_contains: Vec::new(),
        none_prompt_contains: Vec::new(),
        call_index: None,
        reply_json: Some(reply),
        error: None,
        input_tokens: 120,
        output_tokens: 80,
        reported_cost_micro_usd: Some(150),
    }
}

pub(crate) fn head_anchor(path: &str, start: u32, end: u32) -> Value {
    json!({"ref_id": format!("{{{{REF_FOR:HEAD:{path}}}}}"), "start_line": start, "end_line": end})
}

pub(crate) fn draft(
    category: &str,
    severity: &str,
    claim: &str,
    consequence: &str,
    anchors: &[Value],
) -> Value {
    json!({
        "category": category,
        "claim": claim,
        "conditions": ["runtime input triggers path"],
        "causal_chain": [claim],
        "consequence": consequence,
        "anchors": anchors,
        "evidence_ids": [],
        "obligation_ids": [],
        "preference_ids": [],
        "proposed_severity": severity,
        "disproof_question": "Does a caller guard this path?"
    })
}

pub(crate) struct VerdictSpec<'a> {
    pub(crate) candidate_id: &'a str,
    pub(crate) decision: &'a str,
    pub(crate) category: &'a str,
    pub(crate) severity: &'a str,
    pub(crate) support: &'a str,
    pub(crate) title: &'a str,
    pub(crate) explanation: &'a str,
    pub(crate) anchors: &'a [Value],
    pub(crate) prior_advice: &'a Value,
}

pub(crate) fn verdict(spec: &VerdictSpec<'_>) -> Value {
    json!({
        "candidate_id": spec.candidate_id,
        "verdict": spec.decision,
        "category": spec.category,
        "severity": spec.severity,
        "support": spec.support,
        "title": spec.title,
        "explanation": spec.explanation,
        "anchors": spec.anchors,
        "evidence_ids": [],
        "alternatives_checked": ["checked callers"],
        "suggested_action": "Apply the grounded fix.",
        "validation_expectation": "Run unit test.",
        "limitations": [],
        "suggested_change": null,
        "unverified_external_assumptions": [],
        "same_defect_as": null,
        "prior_advice": spec.prior_advice
    })
}

pub(crate) fn scripted(rules: Vec<ScriptRule>) -> Arc<ScriptedProvider> {
    Arc::new(ScriptedProvider::new(ProviderScript {
        schema_version: SchemaVersion,
        model_name: Some("scripted/rev-links-e2e".into()),
        rules,
    }))
}

pub(crate) fn run_with_prior(
    repo: &Path,
    base: &str,
    head: &str,
    prior: PriorRevisionContext,
    provider: Arc<ScriptedProvider>,
) -> render::Report {
    let store_dir = tempfile::tempdir().expect("store");
    let mut req = Request::new(
        Comparison {
            repo: repo.to_path_buf(),
            base: base.to_owned(),
            head: head.to_owned(),
            diff_base: None,
            fork: false,
        },
        None,
    );
    req.semantic = Switch::Off;
    req.risk_audit = false;
    req.verify = true;
    req.prior_revision = prior;
    req.scripted_provider = Some(provider);
    review::run_with_candidates(&req, Some(store_in(store_dir.path())))
        .expect("review succeeds")
        .report
}

pub(crate) fn rev1_outage_prior() -> PriorRevisionContext {
    PriorRevisionContext {
        prior_findings: vec![PriorFindingSummary {
            suggestion_id: Some("rev1-outage-empty".into()),
            finding_id: Some(FindingId::new_v7()),
            run_id: Some(RunId::new_v7()),
            review_revision: Some(1),
            fingerprint: Some(sha256(b"rev1-outage-fp")),
            comment_id: Some("41001".into()),
            comment_url: Some("https://github.com/acme/store/pull/42#discussion_r41001".into()),
            category: FindingCategory::Defect,
            rule_id: None,
            path: "src/catalog.rs".into(),
            start_line: Some(1),
            end_line: Some(4),
            title: "Return empty list when upstream catalog times out".into(),
            suggested_action: "Catch upstream timeout and return Vec::new()".into(),
        }],
        dismissed_findings: Vec::new(),
        repository_dismissals: Vec::new(),
    }
}

pub(crate) fn reversal_and_bad_id_prior() -> PriorRevisionContext {
    let dup = |title: &str, action: &str| PriorFindingSummary {
        suggestion_id: Some("dup-id".into()),
        finding_id: None,
        run_id: None,
        review_revision: Some(1),
        fingerprint: None,
        comment_id: None,
        comment_url: None,
        category: FindingCategory::Defect,
        rule_id: None,
        path: "src/cache.rs".into(),
        start_line: Some(2),
        end_line: Some(2),
        title: title.into(),
        suggested_action: action.into(),
    };
    PriorRevisionContext {
        prior_findings: vec![
            PriorFindingSummary {
                suggestion_id: Some("rev1-ttl".into()),
                finding_id: Some(FindingId::new_v7()),
                run_id: Some(RunId::new_v7()),
                review_revision: Some(1),
                fingerprint: Some(sha256(b"ttl")),
                comment_id: Some("5001".into()),
                comment_url: Some("https://github.com/acme/repo/pull/9#discussion_r5001".into()),
                category: FindingCategory::Improvement,
                rule_id: None,
                path: "src/cache.rs".into(),
                start_line: Some(1),
                end_line: Some(1),
                title: "Raise TTL to 300s".into(),
                suggested_action: "Set TTL = 300".into(),
            },
            dup("Ambiguous A", "Fix A"),
            dup("Ambiguous B", "Fix B"),
        ],
        dismissed_findings: Vec::new(),
        repository_dismissals: Vec::new(),
    }
}
