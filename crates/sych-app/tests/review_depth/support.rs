use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

pub const ROUTING_POLICY: &str = r#"schema_version: 1
review:
  language: en
review_depth:
  default_mode: fast_static
  branches:
    - match: ["main", "release/**"]
      mode: deep_verification
    - match: ["develop"]
      head_match: ["hotfix/**"]
      mode: deep_verification
    - match: ["develop", "feat/**"]
      mode: fast_static
      budget:
        max_attempts: 4
        max_cost_micro_usd: 100000
  escalate:
    - change_classes: [migration, auth, infrastructure, ci_config, error_handling]
      to: deep_verification
      budget:
        max_attempts: 10
        max_cost_micro_usd: 500000
    - paths: ["payments/**"]
      to: standard
  budgets:
    fast_static:
      max_attempts: 4
      max_cost_micro_usd: 100000
    standard:
      max_attempts: 8
      max_cost_micro_usd: 300000
    deep_verification:
      max_attempts: 12
      max_cost_micro_usd: 600000
  on_verification_unavailable: fallback_static
  on_budget_exhausted: downgrade
"#;

pub const NOOP_EXEC_YAML: &str = r"execution:
  enabled: true
  allowed_profiles: [noop]
  profiles:
    noop:
      image: alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc
      executable: /bin/true
      args: []
      timeout_seconds: 30
";

pub fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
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
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

pub fn commit(repo: &Path, files: &[(&str, &str)], message: &str) -> String {
    for (path, text) in files {
        let full = repo.join(path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }

        fs::write(full, text).expect("write");
    }
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-qm", message]);
    git(repo, &["rev-parse", "HEAD"])
}

pub fn init_routed_repo(dir: &Path, policy: &str) -> PathBuf {
    let repo = dir.join("repo");
    fs::create_dir_all(&repo).expect("repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    commit(
        &repo,
        &[
            (".sych/config.yaml", policy),
            ("src/lib.rs", "pub fn a() -> u32 { 1 }\n"),
            ("src/parse.py", "def load(x):\n    return int(x)\n"),
        ],
        "base",
    );
    git(&repo, &["branch", "develop"]);
    repo
}

pub fn write_named_config(
    dir: &Path,
    name: &str,
    endpoint: &str,
    tenant_daily: u64,
    deep_price_out: u64,
    execution_yaml: &str,
) -> PathBuf {
    let cfg_dir = dir.join("user-config");
    fs::create_dir_all(&cfg_dir).expect("cfg dir");
    fs::write(
        cfg_dir.join("prices.json"),
        format!(
            r#"{{"schema_version":1,"revision":"test","prices":{{"deepseek/deepseek-v4.1-flash":{{"input_per_mtok":300000,"output_per_mtok":1200000}},"openai/gpt-deep":{{"input_per_mtok":5000000,"output_per_mtok":{deep_price_out}}}}}}}"#
        ),
    )
    .expect("prices");
    let cfg = cfg_dir.join(name);
    let analysis_cap = tenant_daily.min(600_000);
    let side_cap = tenant_daily.min(100_000);
    fs::write(
        &cfg,
        format!(
            "schema_version: 1
mode: personal
budgets:
  analysis:
    max_cost_micro_usd: {analysis_cap}
    max_attempts: 12
    max_input_tokens: 512000
    max_output_tokens: 24000
    max_output_tokens_per_request: 2000
    max_parallel_calls: 1
    active_deadline_seconds: 300
  tour:
    max_cost_micro_usd: {side_cap}
  followup_session:
    max_cost_micro_usd: {side_cap}
  tenant_daily:
    max_cost_micro_usd: {tenant_daily}
  tenant_monthly:
    max_cost_micro_usd: 60000000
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
      max_units_per_call: 1
    deep_api:
      provider: openrouter
      model: openai/gpt-deep
      billing_kind: api_usage
      enforcement: api_hard
      upstreams: [openai]
      max_units_per_call: 1
  roles:
    reviewer: cheap_api
    verifier: cheap_api
    risk_auditor: deep_api
  deep_roles:
    verifier: deep_api
    risk_auditor: deep_api
  price_catalog_file: prices.json
{execution_yaml}
"
        ),
    )
    .expect("write sych.yaml");
    cfg
}

pub fn write_config(
    dir: &Path,
    endpoint: &str,
    tenant_daily: u64,
    deep_price_out: u64,
    execution_yaml: &str,
) -> PathBuf {
    write_named_config(
        dir,
        "sych.yaml",
        endpoint,
        tenant_daily,
        deep_price_out,
        execution_yaml,
    )
}

pub fn run_sych(dir: &Path, cwd: &Path, cfg: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sych"))
        .current_dir(cwd)
        .env("XDG_CONFIG_HOME", dir.join("user-config"))
        .env("XDG_DATA_HOME", dir.join("user-data"))
        .args(args)
        .arg("--config")
        .arg(cfg)
        .output()
        .expect("sych")
}

pub fn run_json(dir: &Path, cwd: &Path, cfg: &Path, args: &[&str]) -> Value {
    let out = run_sych(dir, cwd, cfg, args);
    assert!(
        out.status.success(),
        "sych {args:?} failed ({:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    serde_json::from_slice(&out.stdout).expect("valid json")
}

pub fn review_fake(dir: &Path, repo: &Path, cfg: &Path, base: &str) -> Value {
    run_json(
        dir,
        repo,
        cfg,
        &[
            "review",
            "--base",
            base,
            "--models",
            "fake",
            "--semantic",
            "off",
            "--format",
            "json",
        ],
    )
}

pub fn review_roles(dir: &Path, repo: &Path, cfg: &Path, base: &str, extra: &[&str]) -> Value {
    let mut args = vec![
        "review",
        "--base",
        base,
        "--models",
        "roles",
        "--semantic",
        "off",
        "--format",
        "json",
    ];
    args.extend_from_slice(extra);
    run_json(dir, repo, cfg, &args)
}

pub fn skipped_names(routing: &Value) -> Vec<String> {
    routing["skipped_checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["check"].as_str().map(str::to_owned))
        .collect()
}

pub fn init_two_file_budget_repo(dir: &Path, policy: &str) -> PathBuf {
    let repo = dir.join("repo");
    fs::create_dir_all(&repo).expect("repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    commit(
        &repo,
        &[
            (".sych/config.yaml", policy),
            ("src/a.rs", "pub fn a() -> u32 { 1 }\n"),
            ("src/b.rs", "pub fn b() -> u32 { 2 }\n"),
        ],
        "base",
    );
    git(&repo, &["branch", "develop"]);
    git(&repo, &["checkout", "-qb", "feat/work", "main"]);
    commit(
        &repo,
        &[
            ("src/a.rs", "pub fn a() -> u32 { 10 }\n"),
            ("src/b.rs", "pub fn b() -> u32 { 20 }\n"),
        ],
        "two changed files",
    );
    repo
}
