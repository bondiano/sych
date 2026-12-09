//! `sych review --estimate` pins and plans the review, then stops before the first model call:
//! no model is asked and no run is stored; the real run on the same snapshot stays within the
//! estimate, and without a terminal it never asks for confirmation.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

mod fake_model;

fn git(repo: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A repository on `feat` with two changed files, and a config whose model route is the fake
/// model at `endpoint`; it asks before any run over zero micro-USD.
fn setup(endpoint: &str) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let repo = dir.path().join("repo");
    fs::create_dir_all(repo.join("src")).expect("repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("src/lib.rs"), "pub fn a() {}\n").expect("write");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "base"]);
    git(&repo, &["checkout", "-qb", "feat"]);
    fs::write(repo.join("src/b.rs"), "pub fn b() -> u32 {\n    1\n}\n").expect("write");
    fs::write(repo.join("src/c.rs"), "pub fn c() -> u32 {\n    2\n}\n").expect("write");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "change"]);

    let config = dir.path().join("user-config");
    fs::create_dir_all(&config).expect("config dir");
    fs::write(
        config.join("prices.json"),
        r#"{"schema_version":1,"revision":"test","prices":{"deepseek/deepseek-v4.1-flash":{"input_per_mtok":300000,"output_per_mtok":1200000}}}"#,
    )
    .expect("prices");
    // `CARGO_PKG_NAME` is set for every test process; the fake model ignores the key.
    fs::write(
        config.join("sych.yaml"),
        format!(
            "schema_version: 1
mode: personal
confirm_above_micro_usd: 0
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
  roles:
    reviewer: cheap_api
  price_catalog_file: prices.json
"
        ),
    )
    .expect("config");
    dir
}

fn review(dir: &Path, models: &str, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sych"))
        .current_dir(dir.join("repo"))
        .env("XDG_CONFIG_HOME", dir.join("user-config"))
        .env("XDG_DATA_HOME", dir.join("user-data"))
        .args(["review", "--base", "main", "--models", models])
        .arg("--config")
        .arg(dir.join("user-config/sych.yaml"))
        .args(extra)
        .output()
        .expect("sych")
}

fn json(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json")
}

/// Every file under `dir` but the two config files and the repository's sources.
fn written(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                if !path.ends_with(".git") {
                    stack.push(path);
                }
            } else {
                found.push(path.strip_prefix(dir).expect("under").display().to_string());
            }
        }
    }
    found.retain(|p| !p.starts_with("repo/src") && !p.starts_with("user-config/"));
    found
}

#[test]
fn an_estimate_asks_no_model_and_stores_nothing() {
    let model = fake_model::start();
    let dir = setup(&model.endpoint);
    let estimate = json(&review(
        dir.path(),
        "roles",
        &["--estimate", "--format", "json"],
    ));
    assert_eq!(model.calls(), Vec::<String>::new(), "no model call");
    assert_eq!(written(dir.path()), Vec::<String>::new(), "nothing stored");
    assert_eq!(estimate["upper_bound"], true);
    assert_eq!(estimate["units"].as_array().map(Vec::len), Some(2));
    assert_eq!(estimate["max_attempts"], 12);
    // 512k input × $0.30/M + 24k output × $1.20/M, under the $0.60 analysis cap.
    assert_eq!(estimate["max_cost"], 182_400);
    assert_eq!(estimate["routes"][0]["profile"], "cheap_api");

    let text = review(dir.path(), "roles", &["--estimate"]);
    assert_eq!(model.calls(), Vec::<String>::new(), "no model call");
    assert_eq!(written(dir.path()), Vec::<String>::new(), "nothing stored");
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.starts_with("Estimate: an upper bound"), "{text}");
    assert!(text.contains("$0.182400"), "{text}");
}

#[test]
fn the_real_run_stays_within_its_estimate_and_never_asks_without_a_terminal() {
    let model = fake_model::start();
    let dir = setup(&model.endpoint);
    let estimate = json(&review(
        dir.path(),
        "roles",
        &["--estimate", "--format", "json"],
    ));
    // `confirm_above_micro_usd: 0`, but stdin is no terminal: the run goes ahead.
    let report = json(&review(dir.path(), "roles", &["--format", "json"]));
    let usage = &report["review_result"]["usage_summary"];
    assert!(usage["model_attempts"].as_u64().expect("attempts") > 0);
    let within = |used: &Value, cap: &Value| {
        used.as_u64().expect("used") <= cap.as_u64().expect("a ceiling")
    };
    assert!(within(&usage["model_attempts"], &estimate["max_attempts"]));
    assert!(within(
        &usage["input_tokens"],
        &estimate["max_input_tokens"]
    ));
    assert!(within(
        &usage["output_tokens"],
        &estimate["max_output_tokens"]
    ));
    assert!(within(&usage["cost"]["known"], &estimate["max_cost"]));
    assert!(within(
        &usage["cost"]["reference_estimate"],
        &estimate["max_cost"]
    ));
}

#[test]
fn the_fake_model_costs_nothing_and_estimate_conflicts_with_outputs() {
    let model = fake_model::start();
    let dir = setup(&model.endpoint);
    let estimate = json(&review(
        dir.path(),
        "fake",
        &["--estimate", "--format", "json"],
    ));
    assert_eq!(estimate["max_cost"], 0);
    assert_eq!(estimate["routes"], Value::Array(Vec::new()));
    for flags in [
        &["--estimate", "--yes"][..],
        &["--estimate", "--out-dir", "out"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_sych"))
            .current_dir(dir.path().join("repo"))
            .args(["review", "--models", "fake"])
            .args(flags)
            .output()
            .expect("sych");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{flags:?}: {stderr}");
        assert!(
            stderr.contains("cannot be used with"),
            "{flags:?}: {stderr}"
        );
    }
}
