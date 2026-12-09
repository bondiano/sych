//! A local review takes the latest completed run of the same branch as its parent and reuses
//! its model answers: a second review of the same snapshot makes no model call; one after an
//! uncommitted fix asks only about the fixed file; `--fresh`, another branch and `--parent` of an unknown run
//! take nothing.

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

fn commit(repo: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        let path = repo.join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-qm", "change"]);
}

/// A repository on `feat` with two changed files, and a user config whose model route is the
/// fake model at `endpoint`.
fn setup(endpoint: &str) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let repo = dir.path().join("repo");
    fs::create_dir_all(&repo).expect("repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    commit(&repo, &[("src/lib.rs", "pub fn a() {}\n")]);
    git(&repo, &["checkout", "-qb", "feat"]);
    commit(
        &repo,
        &[
            ("src/b.rs", "pub fn b() -> u32 {\n    1\n}\n"),
            ("docs/c.rs", "pub fn c() -> u32 {\n    2\n}\n"),
        ],
    );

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
      # One discovery call per changed file, so an edit re-asks only its own.
      max_units_per_call: 1
  roles:
    reviewer: cheap_api
  price_catalog_file: prices.json
"
        ),
    )
    .expect("config");
    dir
}

fn review(dir: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sych"))
        .current_dir(dir.join("repo"))
        .env("XDG_CONFIG_HOME", dir.join("user-config"))
        .env("XDG_DATA_HOME", dir.join("user-data"))
        .args([
            "review", "--base", "main", "--models", "roles", "--format", "json",
        ])
        .arg("--config")
        .arg(dir.join("user-config/sych.yaml"))
        .args(extra)
        .output()
        .expect("sych")
}

fn reviewed(dir: &Path, extra: &[&str]) -> Value {
    let out = review(dir, extra);
    assert!(
        out.status.success(),
        "sych review {extra:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json")
}

fn usage(report: &Value) -> (u64, u64) {
    let u = &report["review_result"]["usage_summary"];
    (
        u["model_attempts"].as_u64().unwrap_or(0),
        u["reused_calls"].as_u64().unwrap_or(0),
    )
}

fn findings(report: &Value) -> &Value {
    &report["review_result"]["findings"]
}

#[test]
fn a_second_review_of_the_same_branch_reuses_every_answer() {
    let model = fake_model::start();
    let dir = setup(&model.endpoint);
    let first = reviewed(dir.path(), &[]);
    let calls = model.calls().len();
    assert!(calls > 0, "the first review asks the model");
    assert_eq!(usage(&first).1, 0);

    let second = reviewed(dir.path(), &[]);
    assert_eq!(model.calls().len(), calls, "no model call the second time");
    assert_eq!(usage(&second), (0, calls as u64));
    // The reused answers cost money when they were made: the list price of the metered route.
    let saved = &second["review_result"]["usage_summary"]["saved"];
    assert!(saved.as_u64().is_some_and(|m| m > 0), "{saved}");
    assert_eq!(findings(&second), findings(&first));

    // --fresh asks again, and reuses nothing.
    let fresh = reviewed(dir.path(), &["--fresh"]);
    assert_eq!(model.calls().len(), 2 * calls);
    assert_eq!(usage(&fresh).1, 0);
}

#[test]
fn an_uncommitted_fix_asks_only_about_its_file_and_another_branch_starts_over() {
    let model = fake_model::start();
    let dir = setup(&model.endpoint);
    reviewed(dir.path(), &[]);
    assert_eq!(
        model.calls().len(),
        2,
        "one discovery call per changed file"
    );

    // Two uncommitted fixes in turn on the same branch: the change and its intent stay the
    // same, so the second asks only about the file it changed.
    let repo = dir.path().join("repo");
    let fix = |n: u32| {
        let text = format!("pub fn b() -> u32 {{\n    {n}\n}}\n");
        fs::write(repo.join("src/b.rs"), text).expect("edit");
        reviewed(dir.path(), &["--worktree"])
    };
    fix(3);
    let calls = model.calls().len();
    let (made, reused) = usage(&fix(4));
    assert_eq!(
        (made, reused),
        (1, 1),
        "only the fixed file is asked about again"
    );
    assert_eq!(model.calls().len(), calls + 1);

    // The same change on another branch is another change: nothing to reuse.
    git(&repo, &["checkout", "-q", "--", "src/b.rs"]);
    git(&repo, &["checkout", "-qb", "other"]);
    let other = reviewed(dir.path(), &[]);
    assert_eq!(usage(&other).1, 0);
}

#[test]
fn a_parent_must_be_a_run_of_this_repository() {
    let model = fake_model::start();
    let dir = setup(&model.endpoint);
    let out = review(
        dir.path(),
        &["--parent", "01900000-0000-7000-8000-000000000001"],
    );
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("is not a run of this repository"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(model.calls(), Vec::<String>::new(), "no model call");

    let out = review(dir.path(), &["--parent", "nope"]);
    assert_eq!(out.status.code(), Some(2));
    let out = review(
        dir.path(),
        &[
            "--parent",
            "01900000-0000-7000-8000-000000000001",
            "--fresh",
        ],
    );
    assert_eq!(out.status.code(), Some(2), "--parent and --fresh conflict");
}
