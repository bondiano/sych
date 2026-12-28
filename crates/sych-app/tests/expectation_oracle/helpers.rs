//! Shared git, execution-profile, runner, and scripted-provider helpers for
//! `tests/expectation_oracle.rs`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use sych_adapters::execution::{
    IsolatedRunner, SideRunOutput, SideRunRequest, materialize_fresh_workspace,
};
use sych_app::args::{Comparison, Switch};
use sych_app::quality::scripted_provider::{ProviderScript, ScriptRule, ScriptedProvider};
use sych_app::review::{self, Request};
use sych_app::{render, snapshot, storage};
use sych_core::config::{Execution, ExecutionProfile, ProfileArg};
use sych_core::runtime_decision::ComparisonPolicy;
use sych_core::typed_checks::{
    HttpCheckPolicy, HttpCheckSpec, HttpMethod, TypedCheckSpec, TypedChecksProfile,
};
use sych_core::{CiFormat, RoutingBudget, SchemaVersion, SourceSnapshotId};
use sych_storage::{Database, Storage, StoreConfig};
use tempfile::TempDir;

pub(crate) const TEST_IMAGE: &str =
    "ghcr.io/sych/fixture@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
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
        write_rel(dir.path(), rel, content);
    }
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "base"]);
    let base = git(dir.path(), &["rev-parse", "HEAD"]);

    let head = add_branch_commit(dir.path(), "feat/oracle-a", &base, head_files, "head a");
    (dir, base, head)
}

pub(crate) fn add_branch_commit(
    repo: &Path,
    branch: &str,
    from: &str,
    files: &[(&str, &str)],
    msg: &str,
) -> String {
    git(repo, &["checkout", "-q", "-B", branch, from]);
    for (rel, content) in files {
        write_rel(repo, rel, content);
    }
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", msg]);
    git(repo, &["rev-parse", "HEAD"])
}

fn write_rel(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }

    fs::write(path, content).expect("write");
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

pub(crate) fn execution_config(
    enabled: bool,
    allowed: bool,
    methods: Vec<HttpMethod>,
    prefixes: Vec<&str>,
) -> Execution {
    let allowed_profiles = if allowed {
        vec!["api-oracle".into()]
    } else {
        Vec::new()
    };
    Execution {
        enabled,
        allowed_profiles,
        profiles: BTreeMap::from([(
            "api-oracle".into(),
            ExecutionProfile {
                image: TEST_IMAGE.into(),
                executable: "/bin/sh".into(),
                args: vec![ProfileArg::Literal("scripts/observe.sh".into())],
                timeout_seconds: 30,
                report: Some(CiFormat::RuntimeObservation),
                memory_mb: 256,
                cpu_millis: 1000,
                pids: 32,
                compare_base: true,
                structured_observations: true,
                seed: Some("oracle-seed-1".into()),
                stability: Some(ComparisonPolicy::default()),
                expectations: Vec::new(),
                typed_checks: Some(TypedChecksProfile {
                    http: Some(HttpCheckPolicy {
                        base_url: None,
                        allowed_methods: methods,
                        allowed_path_prefixes: prefixes.into_iter().map(str::to_owned).collect(),
                        allowed_request_headers: vec!["content-type".into()],
                        max_request_body_bytes: 65_536,
                        max_response_body_bytes: 262_144,
                        timeout_ms: 5_000,
                    }),
                    sql: None,
                    functional: None,
                    browser: None,
                    checks: Vec::new(),
                    derive_expectations: true,
                }),
                environment_recipe: None,
                platform: None,
            },
        )]),
        max_kept_checks_per_review: None,
        max_kept_check_seconds: None,
        remote_dispatch: None,
    }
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

pub(crate) fn req_check_rule(ids: &[&str]) -> ScriptRule {
    let items: Vec<Value> = ids
        .iter()
        .map(|id| {
            json!({
                "criterion_id": id,
                "status": "CHECK_MANUALLY",
                "rationale": "Static review deferred runtime boundary checks to isolated execution.",
                "anchors": [],
                "evidence_ids": [],
                "remaining_question": "Confirm runtime behavior against boundary values.",
                "manual_reason": "RUNTIME_CHECK_COMPANION"
            })
        })
        .collect();
    ScriptRule {
        schema_name: "requirements_check".into(),
        all_prompt_contains: Vec::new(),
        any_prompt_contains: Vec::new(),
        none_prompt_contains: Vec::new(),
        call_index: None,
        reply_json: Some(json!({ "items": items, "context_requests": [] })),
        error: None,
        input_tokens: 120,
        output_tokens: 60,
        reported_cost_micro_usd: Some(120),
    }
}

pub(crate) fn oracle_rule(
    all_contains: &[&str],
    none_contains: &[&str],
    call_index: Option<usize>,
    reply: Value,
) -> ScriptRule {
    ScriptRule {
        schema_name: "expectation_oracle".into(),
        all_prompt_contains: all_contains.iter().map(|s| (*s).to_owned()).collect(),
        any_prompt_contains: Vec::new(),
        none_prompt_contains: none_contains.iter().map(|s| (*s).to_owned()).collect(),
        call_index,
        reply_json: Some(reply),
        error: None,
        input_tokens: 150,
        output_tokens: 110,
        reported_cost_micro_usd: Some(180),
    }
}

pub(crate) fn scripted(rules: Vec<ScriptRule>) -> Arc<ScriptedProvider> {
    Arc::new(ScriptedProvider::new(ProviderScript {
        schema_version: SchemaVersion,
        model_name: Some("scripted/oracle-e2e".into()),
        rules,
    }))
}

/// Workspace-driven runner that executes the derived typed HTTP checks against a simple
/// workspace config file (`api_spec.json`) materialized cleanly from each Git side.
pub(crate) struct WorkspaceFixtureRunner {
    calls: AtomicUsize,
}

impl WorkspaceFixtureRunner {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
        })
    }

    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl IsolatedRunner for WorkspaceFixtureRunner {
    fn run_side(&self, req: &SideRunRequest<'_>) -> Result<SideRunOutput, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let (_dir, _root, workspace, left_out) =
            materialize_fresh_workspace(req.snapshot, req.side)?;
        let spec_text = fs::read_to_string(workspace.join("api_spec.json"))
            .map_err(|e| format!("missing api_spec.json: {e}"))?;
        let spec: Value = serde_json::from_str(&spec_text).map_err(|e| e.to_string())?;
        let plan = req
            .typed_checks
            .ok_or_else(|| "missing typed_checks plan".to_owned())?;

        let mut observations = Vec::new();
        for check in &plan.checks {
            let TypedCheckSpec::Http(http) = check else {
                return Err("fixture runner only simulates HTTP checks".into());
            };
            let obs = simulate_http(&spec, http)?;
            observations.push(obs);
        }

        let payload = json!({
            "schema_version": 1,
            "scenario_id": req.label,
            "observations": observations
        });
        Ok(SideRunOutput {
            stdout: serde_json::to_string(&payload).expect("json"),
            exit: None,
            left_out,
            artifacts: Vec::new(),
        })
    }
}

fn simulate_http(spec: &Value, http: &HttpCheckSpec) -> Result<Value, String> {
    match http.path.as_str() {
        "/orders" => {
            let qty = http
                .body
                .as_ref()
                .and_then(|b| b.get("quantity"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let max_qty = spec["max_qty"].as_i64().unwrap_or(i64::MAX);
            let status = if (1..=max_qty).contains(&qty) {
                200
            } else {
                400
            };
            Ok(json!({
                "id": http.id,
                "exit_code": 0,
                "scalars": {
                    "http_status": status
                }
            }))
        }
        "/profile" => {
            let schema_version = spec["schema_version"].as_i64().unwrap_or(1);
            let currency = spec["currency"].as_str().unwrap_or("USD");
            Ok(json!({
                "id": http.id,
                "exit_code": 0,
                "scalars": {
                    "http_status": 200,
                    "schema_version": schema_version,
                    "currency": currency
                }
            }))
        }
        "/healthz" => {
            let Some(status) = spec.get("healthz_status").and_then(Value::as_i64) else {
                return Err("endpoint /healthz does not exist on this revision".into());
            };
            Ok(json!({
                "id": http.id,
                "exit_code": 0,
                "scalars": {
                    "http_status": status,
                    "ok": status == 200
                }
            }))
        }
        other => Err(format!("unknown simulated route {other}")),
    }
}

pub(crate) fn capture_snap_id(repo: &Path, base: &str, head: &str) -> SourceSnapshotId {
    snapshot::capture(&Comparison {
        repo: repo.to_path_buf(),
        base: base.to_owned(),
        head: head.to_owned(),
        diff_base: None,
        fork: false,
    })
    .expect("capture snapshot")
    .snapshot
    .id
}

pub(crate) struct RunOracleOpts<'a> {
    pub(crate) repo: &'a Path,
    pub(crate) store: StoreConfig,
    pub(crate) base: &'a str,
    pub(crate) head: &'a str,
    pub(crate) fork: bool,
    pub(crate) req_file: &'a Path,
    pub(crate) execution: Execution,
    pub(crate) provider: Arc<ScriptedProvider>,
    pub(crate) runner: Arc<dyn IsolatedRunner>,
    pub(crate) max_attempts: Option<u32>,
    pub(crate) ci_imported: Vec<sych_core::CiFacts>,
}

pub(crate) fn run_oracle_review(opts: RunOracleOpts<'_>) -> render::Report {
    let mut req = Request::new(
        Comparison {
            repo: opts.repo.to_path_buf(),
            base: opts.base.to_owned(),
            head: opts.head.to_owned(),
            diff_base: None,
            fork: opts.fork,
        },
        None,
    );
    req.semantic = Switch::Off;
    req.risk_audit = false;
    req.verify = false;
    req.requirements_file = Some(opts.req_file.to_path_buf());
    req.execution = Some(opts.execution);
    req.scripted_provider = Some(opts.provider);
    req.isolated_runner = Some(opts.runner);
    req.ci_imported = opts.ci_imported;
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
