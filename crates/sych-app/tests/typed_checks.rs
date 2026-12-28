//! End-to-end offline tests for typed HTTP, read-only SQL, and functional checks (`#369`):
//! - Executes the shipped `examples/personal/typed-checks.yaml` profile against a self-contained
//!   loopback order service + disposable `SQLite` DB + functional event trace across `DIFF_BASE` vs `HEAD`
//! - Proves refusal of disallowed operations, mutating SQL, forks, disabled execution, redaction,
//!   and explicit gaps for unreachable fixtures and missing traces

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, SqliteConnection};
use sych_adapters::execution::{
    FunctionalActionHandler, FunctionalActionOutput, IsolatedRunner, SideRunOutput, SideRunRequest,
    TypedCheckRuntime, execute_typed_plan, materialize_fresh_workspace,
};
use sych_app::args::{Comparison, ModelSelection, Switch};
use sych_app::{render, review, storage};
use sych_core::config::{Execution, ServerConfig};
use sych_core::runtime_decision::RuntimeVerdict;
use sych_core::runtime_obs::{ObservedEvent, ScalarValue};
use sych_core::typed_checks::{
    FunctionalCheckSpec, ReadOnlySqlCheckSpec, TypedCheckGap, TypedCheckGapCode, TypedCheckPlan,
    TypedCheckSpec, TypedChecksProfile,
};
use sych_core::{Redactor, SchemaVersion};
use sych_storage::{Database, Storage, StoreConfig};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::runtime::Builder;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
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
    String::from_utf8(out.stdout)
        .expect("utf8")
        .trim()
        .to_owned()
}

fn commit(dir: &Path, file: &str, content: &str, msg: &str) -> String {
    let path = dir.join(file);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, content).expect("write");
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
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

fn sample_execution(enabled: bool, allowed: bool) -> Execution {
    let example_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/personal/typed-checks.yaml");
    let yaml = fs::read_to_string(&example_path).expect("read example");
    let mut cfg = ServerConfig::parse("typed-checks.yaml", &yaml).expect("example config valid");
    assert_eq!(cfg.execution.problems(), Vec::new());
    cfg.execution.enabled = enabled;
    if !allowed {
        cfg.execution.allowed_profiles.clear();
    }

    // Add a secret-named extraction field on the first HTTP check to verify redaction end-to-end.
    let profile = cfg
        .execution
        .profiles
        .get_mut("order-idempotency")
        .expect("profile");
    if let Some(typed) = profile.typed_checks.as_mut()
        && let Some(TypedCheckSpec::Http(first)) = typed.checks.first_mut()
    {
        first
            .extract_json
            .insert("api_secret".into(), "/api_secret".into());
    }

    cfg.execution
}

#[derive(Clone)]
struct AppState {
    idempotent: bool,
    db_path: PathBuf,
    events: Arc<Mutex<Vec<ObservedEvent>>>,
}

async fn handle_create_order(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(_body): Json<Value>,
) -> Json<Value> {
    let key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("missing")
        .to_owned();
    let opts = SqliteConnectOptions::new()
        .filename(&state.db_path)
        .create_if_missing(false);
    let mut conn = SqliteConnection::connect_with(&opts)
        .await
        .expect("open db");
    let existing: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM orders WHERE idempotency_key = ?1")
            .bind(&key)
            .fetch_one(&mut conn)
            .await
            .expect("count");
    if !state.idempotent || existing == 0 {
        sqlx::query("INSERT INTO orders (idempotency_key) VALUES (?1)")
            .bind(&key)
            .execute(&mut conn)
            .await
            .expect("insert order");
        state.events.lock().expect("lock").push(ObservedEvent {
            name: "order_created".into(),
            attributes: BTreeMap::from([("key".into(), ScalarValue::Text(key.clone()))]),
        });
    }

    conn.close().await.expect("close");
    Json(json!({
        "order_id": format!("ord-{key}"),
        "api_secret": "canary-super-secret-token"
    }))
}

struct EventCollector {
    events: Arc<Mutex<Vec<ObservedEvent>>>,
}

impl FunctionalActionHandler for EventCollector {
    fn execute(
        &self,
        _spec: &FunctionalCheckSpec,
    ) -> Result<FunctionalActionOutput, TypedCheckGap> {
        let collected = self.events.lock().expect("lock").clone();
        Ok(FunctionalActionOutput {
            exit_code: 0,
            scalars: BTreeMap::from([(
                "event_count".into(),
                ScalarValue::Integer(i64::try_from(collected.len()).unwrap_or(i64::MAX)),
            )]),
            events: Some(collected),
        })
    }
}

struct OrderFixtureRunner {
    calls: AtomicUsize,
}

impl OrderFixtureRunner {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
        })
    }
}

impl IsolatedRunner for OrderFixtureRunner {
    fn run_side(&self, req: &SideRunRequest<'_>) -> Result<SideRunOutput, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let (_dir, root, workspace, left_out) =
            materialize_fresh_workspace(req.snapshot, req.side)?;
        let mode = fs::read_to_string(workspace.join("order_mode.txt"))
            .map_err(|e| format!("missing order_mode.txt: {e}"))?;
        let idempotent = mode.trim() == "idempotent=true";
        let db_path = root.join("disposable-orders.sqlite");
        assert!(
            !db_path.exists(),
            "disposable SQLite DB must start fresh on every round"
        );
        let policy = req
            .profile
            .typed_checks
            .as_ref()
            .ok_or_else(|| "missing typed_checks policy".to_owned())?;
        let plan = req
            .typed_checks
            .ok_or_else(|| "missing typed_checks plan".to_owned())?;

        let rt = Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let stdout = rt.block_on(run_fixture_round(
            idempotent,
            &db_path,
            policy,
            plan,
            req.label,
            req.profile.seed.as_deref(),
        ))?;

        Ok(SideRunOutput {
            stdout,
            exit: None,
            left_out,
            artifacts: Vec::new(),
        })
    }
}

async fn run_fixture_round(
    idempotent: bool,
    db_path: &Path,
    policy: &TypedChecksProfile,
    plan: &TypedCheckPlan,
    label: &str,
    seed: Option<&str>,
) -> Result<String, String> {
    let create_opts = SqliteConnectOptions::new()
        .filename(db_path)
        .create_if_missing(true);
    let mut init_conn = SqliteConnection::connect_with(&create_opts)
        .await
        .map_err(|e| e.to_string())?;
    sqlx::query(
        "CREATE TABLE orders (id INTEGER PRIMARY KEY AUTOINCREMENT, idempotency_key TEXT NOT NULL)",
    )
    .execute(&mut init_conn)
    .await
    .map_err(|e| e.to_string())?;
    init_conn.close().await.map_err(|e| e.to_string())?;

    let events = Arc::new(Mutex::new(Vec::new()));
    let state = AppState {
        idempotent,
        db_path: db_path.to_path_buf(),
        events: Arc::clone(&events),
    };
    let app = Router::new()
        .route("/orders", post(handle_create_order))
        .with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let base_url = format!("http://{addr}");
    let collector = EventCollector { events };
    let exec = execute_typed_plan(
        policy,
        plan,
        &TypedCheckRuntime {
            http_base_url: Some(&base_url),
            sql_db_path: Some(db_path),
            functional_handler: Some(&collector),
            ..Default::default()
        },
        Redactor::builtin(),
    )
    .await;
    server.abort();

    if !exec.gaps.is_empty() {
        return Err(format!("typed check gaps: {:?}", exec.gaps));
    }

    exec.to_wire_json(label, seed).map_err(|e| e.to_string())
}

fn run_typed_review(
    repo: &Path,
    base: &str,
    head: &str,
    fork: bool,
    exec: Execution,
    runner: Arc<dyn IsolatedRunner>,
) -> render::Report {
    let store_dir = TempDir::new().expect("store");
    let mut req = review::Request::new(
        Comparison {
            repo: repo.to_path_buf(),
            base: base.into(),
            head: head.into(),
            diff_base: None,
            fork,
        },
        Some(ModelSelection::Fake),
    );
    req.semantic = Switch::Off;
    req.execution = Some(exec);
    req.isolated_runner = Some(runner);
    review::run_with_candidates(&req, Some(store_in(store_dir.path())))
        .expect("review completes")
        .report
}

/// AC 1 & AC 4: Retrying POST /orders returns HTTP 200 on both sides, while read-only SQL and
/// functional event checks expose the duplicate row and duplicate event on the faulty head.
#[test]
fn order_retry_fixture_exposes_duplicate_side_effect_across_http_sql_and_events() {
    let repo = TempDir::new().expect("repo");
    git(repo.path(), &["init", "-q", "-b", "main"]);
    let base = commit(repo.path(), "order_mode.txt", "idempotent=true\n", "base");
    let buggy = commit(repo.path(), "order_mode.txt", "idempotent=false\n", "buggy");
    let fixed = commit(repo.path(), "order_mode.txt", "idempotent=true\n", "fixed");

    let runner_bug = OrderFixtureRunner::new();
    let rep_bug = run_typed_review(
        repo.path(),
        &base,
        &buggy,
        false,
        sample_execution(true, true),
        Arc::clone(&runner_bug) as Arc<dyn IsolatedRunner>,
    );
    assert_eq!(rep_bug.runtime_decisions.len(), 1);
    let dec = &rep_bug.runtime_decisions[0];
    assert_eq!(dec.verdict, RuntimeVerdict::ConfirmedRegression);
    assert_eq!(dec.base_attempts, 2);
    assert_eq!(dec.head_attempts, 2);
    assert_eq!(
        dec.violated_expectations.len(),
        2,
        "{:?}",
        dec.violated_expectations
    );

    for fact in &rep_bug.ci_facts {
        if let Some(obs_report) = &fact.runtime_observations {
            let encoded = serde_json::to_string(obs_report).expect("json");
            assert!(
                !encoded.contains("canary-super-secret-token"),
                "secret value leaked into runtime observation: {encoded}"
            );
        }
    }

    let runner_ok = OrderFixtureRunner::new();
    let rep_ok = run_typed_review(
        repo.path(),
        &base,
        &fixed,
        false,
        sample_execution(true, true),
        Arc::clone(&runner_ok) as Arc<dyn IsolatedRunner>,
    );
    assert_eq!(
        rep_ok.runtime_decisions[0].verdict,
        RuntimeVerdict::StableEqual
    );
    assert_eq!(rep_ok.runtime_decisions[0].base_attempts, 2);
    assert_eq!(rep_ok.runtime_decisions[0].head_attempts, 1);
}

/// AC 2, AC 3, AC 4 & AC 5: Sample config validates, forks/disabled/unapproved/invalid plans run
/// zero runners, and missing traces or unreachable fixtures emit explicit gaps.
#[test]
fn refusals_sample_config_and_explicit_gaps_behave_deterministically() {
    let repo = TempDir::new().expect("repo");
    git(repo.path(), &["init", "-q", "-b", "main"]);
    let base = commit(repo.path(), "order_mode.txt", "idempotent=true\n", "base");
    let head = commit(repo.path(), "order_mode.txt", "idempotent=false\n", "head");

    for (fork, enabled, allowed) in [
        (true, true, true),
        (false, false, true),
        (false, true, false),
    ] {
        let runner = OrderFixtureRunner::new();
        let _ = run_typed_review(
            repo.path(),
            &base,
            &head,
            fork,
            sample_execution(enabled, allowed),
            Arc::clone(&runner) as Arc<dyn IsolatedRunner>,
        );
        assert_eq!(
            runner.calls.load(Ordering::SeqCst),
            0,
            "fork={fork} enabled={enabled} allowed={allowed} must start zero runners"
        );
    }

    let mut bad_exec = sample_execution(true, true);
    let typed = bad_exec
        .profiles
        .get_mut("order-idempotency")
        .expect("profile")
        .typed_checks
        .as_mut()
        .expect("typed");
    typed.checks = vec![TypedCheckSpec::ReadOnlySql(ReadOnlySqlCheckSpec {
        id: "rogue_sql".into(),
        query_id: "drop_everything".into(),
        params: BTreeMap::new(),
        max_rows: None,
    })];
    let bad_runner = OrderFixtureRunner::new();
    let bad_rep = run_typed_review(
        repo.path(),
        &base,
        &head,
        false,
        bad_exec,
        Arc::clone(&bad_runner) as Arc<dyn IsolatedRunner>,
    );
    assert_eq!(bad_runner.calls.load(Ordering::SeqCst), 0);
    assert!(
        bad_rep
            .review_result
            .unresolved_questions
            .iter()
            .any(|q| q.contains("TYPED_CHECK_REFUSED")),
        "{:?}",
        bad_rep.review_result.unresolved_questions
    );

    let ok_exec = sample_execution(true, true);
    let mut profile = ok_exec.profiles["order-idempotency"]
        .typed_checks
        .clone()
        .expect("typed");
    // Clear the example's static port 8080 so the test does not depend on local port state.
    profile.http.as_mut().expect("http").base_url = None;
    let plan = TypedCheckPlan {
        schema_version: SchemaVersion,
        checks: profile.checks.clone(),
    };
    let exec = storage::block_on(execute_typed_plan(
        &profile,
        &plan,
        &TypedCheckRuntime {
            http_base_url: None,
            sql_db_path: None,
            functional_handler: None,
            ..Default::default()
        },
        Redactor::builtin(),
    ))
    .expect("runtime");
    assert_eq!(exec.observations, Vec::new());
    assert_eq!(exec.gaps.len(), 4);
    assert!(
        exec.gaps
            .iter()
            .all(|g| g.code == TypedCheckGapCode::UnreachableFixture),
        "{:?}",
        exec.gaps
    );
}
