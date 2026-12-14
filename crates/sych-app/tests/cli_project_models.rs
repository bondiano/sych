//! End-to-end tests for `sych review --project` with real model routes (served by a local
//! fake `OpenRouter` endpoint): deterministic selection + reasons, `budgets.project` estimate,
//! whole-file seeding, existing-code discovery, advisory synthesis citation validation, and
//! `--continue` extending to unselected files without re-paying for the first run's units.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use sqlx::AnyPool;
use sqlx::any::install_default_drivers;
use tempfile::TempDir;

mod fake_model;

fn git(repo: &Path, date: &str, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn sych(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sych"))
        .current_dir(dir)
        .env("XDG_CONFIG_HOME", dir.join("user-config"))
        .env("XDG_DATA_HOME", dir.join("user-data"))
        .args(args)
        .output()
        .expect("sych")
}

fn model_config(dir: &Path, endpoint: &str, max_attempts: Option<u32>) {
    fs::write(
        dir.join("prices.json"),
        r#"{"schema_version":1,"revision":"test","prices":{"deepseek/deepseek-v4.1-flash":{"input_per_mtok":300000,"output_per_mtok":1200000}}}"#,
    )
    .expect("prices");
    let budget = max_attempts.map_or_else(String::new, |cap| {
        format!("budgets:\n  project:\n    max_attempts: {cap}\n    max_cost_micro_usd: 1500000\n")
    });
    fs::write(
        dir.join("sych.yaml"),
        format!(
            "schema_version: 1
mode: personal
models:
  providers:
    openrouter:
      adapter: openrouter
      endpoint: \"{endpoint}\"
      api_key_env: CARGO_PKG_NAME
      allowed_modes: [personal_local]
  profiles:
    cheap_api:
      provider: openrouter
      model: deepseek/deepseek-v4.1-flash
      billing_kind: api_usage
      enforcement: api_hard
      upstreams: [deepseek]
      max_units_per_call: 2
  roles:
    reviewer: cheap_api
    verifier: cheap_api
    explainer: cheap_api
  price_catalog_file: prices.json
{budget}"
        ),
    )
    .expect("config");
}

/// Multi-crate repository with 15 source files across 4 crates (more than `DEFAULT_PROJECT_UNITS = 8`)
/// plus a vendored file that must never be selected.
fn multi_crate_repo(dir: &Path) -> String {
    let repo = dir.join("repo");
    fs::create_dir_all(&repo).expect("repo");
    git(&repo, "2026-06-01T00:00:00Z", &["init", "-q", "-b", "main"]);
    let body = "pub fn work(x: u32) -> u32 {\n    let y = x + 1;\n    y\n}\n".repeat(12);
    let files = [
        "crates/alpha/src/hot.rs",
        "crates/alpha/src/a2.rs",
        "crates/alpha/src/a3.rs",
        "crates/alpha/src/a4.rs",
        "crates/alpha/src/a5.rs",
        "crates/beta/src/b1.rs",
        "crates/beta/src/b2.rs",
        "crates/beta/src/b3.rs",
        "crates/beta/src/b4.rs",
        "crates/gamma/src/g1.rs",
        "crates/gamma/src/g2.rs",
        "crates/gamma/src/g3.rs",
        "crates/delta/src/d1.rs",
        "crates/delta/src/d2.rs",
        "crates/delta/src/d3.rs",
        "vendor/lib/third.rs",
    ];
    for path in files {
        let full = repo.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("dir");
        fs::write(full, &body).expect("write");
    }
    git(&repo, "2026-06-01T00:00:00Z", &["add", "."]);
    git(
        &repo,
        "2026-06-01T00:00:00Z",
        &["commit", "-qm", "initial workspace"],
    );

    // Extra fix commit on crates/alpha/src/hot.rs so it deterministically ranks #1.
    fs::write(
        repo.join("crates/alpha/src/hot.rs"),
        format!("// fix retry logic\n{body}"),
    )
    .expect("hot");
    git(&repo, "2026-06-10T00:00:00Z", &["add", "."]);
    git(
        &repo,
        "2026-06-10T00:00:00Z",
        &["commit", "-qm", "fix(alpha): handle hot path"],
    );
    repo.to_str().expect("utf-8").to_owned()
}

fn user_message(request: &Value) -> &str {
    request["messages"]
        .as_array()
        .and_then(|arr| arr.get(1))
        .and_then(|m| m["content"].as_str())
        .unwrap_or("")
}

fn run_json(dir: &Path, args: &[&str]) -> Value {
    let out = sych(dir, args);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("review json")
}

fn selected_paths(meta: &Value) -> BTreeSet<String> {
    meta["selected"]
        .as_array()
        .expect("selected")
        .iter()
        .map(|s| s["path"].as_str().expect("path").to_owned())
        .collect()
}

fn start_project_model() -> (fake_model::FakeModel, Arc<Mutex<Vec<String>>>) {
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    let model = fake_model::start_with(move |req, schema| match schema {
        "discovery" => {
            let user = user_message(req);
            for line in user.lines() {
                if line.starts_with("crates/")
                    && Path::new(line)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
                {
                    seen_clone.lock().expect("lock").push(line.to_owned());
                }
            }
            if user.contains("crates/alpha/src/hot.rs") {
                json!({
                    "candidates": [{
                        "category": "DEFECT",
                        "claim": "Unchecked addition overflows on u32::MAX",
                        "conditions": ["x == u32::MAX"],
                        "causal_chain": ["x + 1 panics in debug or wraps in release"],
                        "consequence": "Wrong result or panic",
                        "anchors": [{"ref_id": "ref-1", "start_line": 2, "end_line": 3}],
                        "evidence_ids": ["ev-1"],
                        "obligation_ids": [],
                        "preference_ids": [],
                        "proposed_severity": "MEDIUM",
                        "disproof_question": "Does any caller cap x?"
                    }],
                    "context_requests": [],
                    "unresolved_questions": []
                })
            } else {
                fake_model::answer(schema)
            }
        }
        "candidate_verdicts" => json!({
            "verdicts": [{
                "candidate_id": "cand-1",
                "verdict": "CONFIRMED",
                "category": "DEFECT",
                "severity": "MEDIUM",
                "support": "SEMANTIC_ARGUMENT",
                "title": "Unchecked addition in hot path",
                "explanation": "x + 1 overflows when x is u32::MAX.",
                "anchors": [{"ref_id": "ref-1", "start_line": 2, "end_line": 3}],
                "evidence_ids": ["ev-1"],
                "alternatives_checked": ["checked for saturating_add"],
                "suggested_action": "Use saturating_add(1).",
                "validation_expectation": "Test with u32::MAX.",
                "limitations": [],
                "suggested_change": null,
                "unverified_external_assumptions": []
            }],
            "context_requests": []
        }),
        "project_synthesis" => json!({
            "summary": "Prioritize arithmetic safety in alpha before lower-risk cleanup.",
            "themes": [
                {
                    "title": "Arithmetic overflow safety",
                    "priority": 1,
                    "finding_ids": ["f-1", "f-99"],
                    "recommendation": "Replace unchecked addition in alpha/hot.rs first."
                },
                {
                    "title": "Ungrounded theme",
                    "priority": 2,
                    "finding_ids": ["f-404"],
                    "recommendation": "Must be dropped by engine validation."
                }
            ]
        }),
        _ => fake_model::answer(schema),
    });
    (model, seen)
}

fn assert_first_run(
    d: &Path,
    repo_arg: &str,
    model: &fake_model::FakeModel,
    first_res: &Value,
) -> (String, BTreeSet<String>) {
    let first_run = first_res["run_id"].as_str().expect("run_id").to_owned();
    let first_meta = &first_res["project_review"];
    let first_selected = selected_paths(first_meta);
    assert_eq!(first_selected.len(), 8, "{first_selected:?}");
    for crate_prefix in [
        "crates/alpha/",
        "crates/beta/",
        "crates/gamma/",
        "crates/delta/",
    ] {
        assert!(
            first_selected.iter().any(|p| p.starts_with(crate_prefix)),
            "every crate covered: {first_selected:?}"
        );
    }
    assert!(
        !first_selected.iter().any(|p| p.starts_with("vendor/")),
        "vendored path never selected"
    );
    assert_eq!(first_res["coverage"], "PARTIAL");
    assert_eq!(first_res["recommendation"], "ATTENTION_REQUIRED");
    assert_eq!(first_res["findings"].as_array().expect("findings").len(), 1);
    let finding_id = first_res["findings"][0]["id"].as_str().expect("finding id");

    // Synthesis is advisory, keeps only valid finding_ids, and drops ungrounded themes & fake ids.
    let syn = &first_meta["synthesis"];
    assert_eq!(syn["advisory"], true);
    assert_eq!(syn["dropped_citations"], 2);
    let themes = syn["themes"].as_array().expect("themes");
    assert_eq!(themes.len(), 1, "{themes:?}");
    assert_eq!(themes[0]["finding_ids"], json!([finding_id]));

    // Discovery prompt had no diff/BASE framing and synthesis had no source code.
    let reqs = model.requests();
    let disc_req = reqs
        .iter()
        .find(|r| r["response_format"]["json_schema"]["name"] == "discovery")
        .expect("discovery req");
    assert!(!user_message(disc_req).contains("BASE -"));
    let syn_req = reqs
        .iter()
        .find(|r| r["response_format"]["json_schema"]["name"] == "project_synthesis")
        .expect("synthesis req");
    assert!(!user_message(syn_req).contains("pub fn work("));

    // Markdown shows advice & selected files.
    let md_out = sych(
        d,
        &[
            "show",
            "--run",
            &first_run,
            "--repo",
            repo_arg,
            "--config",
            "sych.yaml",
            "--format",
            "markdown",
        ],
    );
    assert!(md_out.status.success());
    let md_text = String::from_utf8_lossy(&md_out.stdout);
    assert!(
        md_text.contains("## Advice (advisory synthesis)"),
        "{md_text}"
    );
    assert!(md_text.contains("## Selected files"), "{md_text}");
    (first_run, first_selected)
}

#[tokio::test(flavor = "current_thread")]
async fn project_review_models_estimate_synthesis_and_continue_work_end_to_end() {
    let (model, seen_discovery_units) = start_project_model();
    let dir = TempDir::new().expect("tempdir");
    let d = dir.path();
    model_config(d, &model.endpoint, None);
    let repo_arg = multi_crate_repo(d);
    let base = [
        "review",
        "--repo",
        &repo_arg,
        "--config",
        "sych.yaml",
        "--models",
        "roles",
        "--semantic",
        "off",
        "--project",
    ];

    // 1. `--estimate` names `budgets.project`, shows selection reasons & unreviewed ranks, calls no model.
    let est = sych(d, &[&base[..], &["--estimate"]].concat());
    assert!(
        est.status.success(),
        "{}",
        String::from_utf8_lossy(&est.stderr)
    );
    let est_text = String::from_utf8_lossy(&est.stdout);
    assert!(
        est_text.contains("(budgets.project and price cards)"),
        "{est_text}"
    );
    assert!(est_text.contains("crates/alpha/src/hot.rs"), "{est_text}");
    assert!(
        est_text.contains("PROJECT_UNSELECTED (rank #"),
        "{est_text}"
    );
    assert!(est_text.contains("- synthesis: up to 1"), "{est_text}");
    assert_eq!(model.calls(), Vec::<String>::new());

    // 2. First real project review selects 8 files covering all 4 crates, synthesizes advice, and leaves 7 unreviewed.
    let first = run_json(d, &[&base[..], &["--format", "json", "--yes"]].concat());
    let (first_run, first_selected) =
        assert_first_run(d, &repo_arg, &model, &first["review_result"]);

    // Ledger recorded Purpose::Project (`PROJECT`).
    install_default_drivers();
    let db = d.join(".sych-data/sych.db");
    let pool = AnyPool::connect(&format!("sqlite://{}", db.display()))
        .await
        .expect("pool");
    let purposes: Vec<String> = sqlx::query_scalar("SELECT DISTINCT purpose FROM model_attempts")
        .fetch_all(&pool)
        .await
        .expect("purposes");
    assert_eq!(purposes, ["PROJECT"]);

    // 3. `--continue` reviews ONLY the 7 unselected files and never sends run 1's units to the model again.
    seen_discovery_units.lock().expect("lock").clear();
    let calls_before = model.calls().len();
    let cont = run_json(
        d,
        &[&base[..], &["--continue", "--format", "json", "--yes"]].concat(),
    );
    let cont_res = &cont["review_result"];
    let cont_meta = &cont_res["project_review"];
    assert_eq!(cont_meta["continued_from"], first_run);
    let cont_selected = selected_paths(cont_meta);
    assert_eq!(cont_selected.len(), 7, "{cont_selected:?}");
    assert!(
        cont_selected.is_disjoint(&first_selected),
        "continue must only review files the first run did not: {cont_selected:?} vs {first_selected:?}"
    );
    assert_eq!(
        cont_meta["carried_forward"]
            .as_array()
            .expect("carried")
            .len(),
        8
    );
    assert_eq!(cont_res["findings"].as_array().expect("findings").len(), 1);
    let second_discovery: BTreeSet<String> = seen_discovery_units
        .lock()
        .expect("lock")
        .iter()
        .cloned()
        .collect();
    assert!(
        second_discovery.is_disjoint(&first_selected),
        "run 1's units must never be sent to discovery again: {second_discovery:?}"
    );
    let new_calls = &model.calls()[calls_before..];
    // 7 files batched 2+2+2+1 = 4 discovery calls (0 verify calls since none triggered) + 0/1 synthesis.
    assert!(
        new_calls
            .iter()
            .filter(|c| c.as_str() == "discovery")
            .count()
            <= 4,
        "only new files called discovery: {new_calls:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn continue_retries_selected_files_whose_discovery_stopped_on_budget() {
    let model = fake_model::start_with(|_req, schema| fake_model::answer(schema));
    let dir = TempDir::new().expect("tempdir");
    let d = dir.path();
    let repo_arg = multi_crate_repo(d);
    let base = [
        "review",
        "--repo",
        &repo_arg,
        "--config",
        "sych.yaml",
        "--models",
        "roles",
        "--semantic",
        "off",
        "--project",
        "--format",
        "json",
        "--yes",
    ];

    // Run 1 can afford only 1 discovery call (verification reserve holds 1 of 2 attempts), so
    // only 2 of the 8 selected files actually complete discovery; the other 6 fail on budget.
    model_config(d, &model.endpoint, Some(2));
    let run1 = run_json(d, &base);
    assert_eq!(run1["review_result"]["execution_outcome"], "LIMIT_REACHED");

    // Run 2 with `--continue` and a full budget carries forward ONLY the 2 files that actually
    // completed discovery and retries the other 6 rather than silently skipping them.
    model_config(d, &model.endpoint, Some(60));
    let run2 = run_json(d, &[&base[..], &["--continue"]].concat());
    let carried = run2["review_result"]["project_review"]["carried_forward"]
        .as_array()
        .expect("carried");
    let selected = run2["review_result"]["project_review"]["selected"]
        .as_array()
        .expect("selected");
    assert_eq!(
        carried.len(),
        2,
        "only the 2 completed units carry forward: {carried:?}"
    );
    assert_eq!(
        selected.len(),
        8,
        "unsearched units are retried alongside remaining files"
    );
}
