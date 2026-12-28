//! Shared fixtures for Issue #372 integration tests: real multi-tenant Axum HTTP server,
//! Git repository with approved target-branch recipe & disposable SQLite schema/seed, and
//! real HTTP worker agent client.

use std::collections::BTreeMap;
use std::fs;
use std::iter::repeat_n;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};

use reqwest::Client;
use serde_json::json;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection, Row, SqliteConnection};
use sych_adapters::execution::{
    CleanFixturePreparer, TemplateCache, load_approved_recipe, resolve_environment_spec,
};
use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::github::Secret;
use sych_app::server::{App, Counters, router};
use sych_core::api::{
    ClaimAssignmentRequest, ClaimAssignmentResponse, RegisterWorkerRequest, RegisterWorkerResponse,
    SubmitAssignmentResultRequest,
};
use sych_core::config::{
    ApiClient, Budgets, Execution, ExecutionProfile, ProfileArg, RemoteDispatchSettings,
};
use sych_core::runtime_dispatch::AssignmentResultEnvelope;
use sych_core::runtime_env::EnvironmentPrepMode;
use sych_core::schedule::{RunInputs, Trigger};
use sych_core::scm::{ChangeSignal, RepositoryRef, WebhookEvent};
use sych_core::{
    CiFormat, EnvironmentId, GitObjectId, RunId, SchemaVersion, SourceSide, Timestamp,
    canonical_json, sha256,
};
use sych_storage::{Admitted, Connection as StoreConn, Database, RunHandle, Storage, StoreConfig};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, MutexGuard};

pub const TEST_IMAGE: &str =
    "alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc";
pub const TEST_IMAGE_V2: &str =
    "alpine:3.21@sha256:0000000000000000000000000000000000000000000000000000000000000002";

pub const OP_A_TOKEN: &str = "op-a-token-0123456789abcdef";
pub const OP_B_TOKEN: &str = "op-b-token-0123456789abcdef";
pub const WRITER_A_TOKEN: &str = "writer-a-token-0123456789ab";

static CLOCK: AtomicI64 = AtomicI64::new(1_800_000_000);
static TEST_SERIAL: Mutex<()> = Mutex::const_new(());

pub async fn lock_clock() -> MutexGuard<'static, ()> {
    let guard = TEST_SERIAL.lock().await;
    CLOCK.store(1_800_000_000, Ordering::SeqCst);
    guard
}

pub fn now() -> Timestamp {
    Timestamp::from_second(CLOCK.load(Ordering::SeqCst)).expect("timestamp")
}

pub fn advance(seconds: i64) {
    CLOCK.fetch_add(seconds, Ordering::SeqCst);
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@sych.test",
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
    String::from_utf8(out.stdout)
        .expect("utf8")
        .trim()
        .to_owned()
}

pub fn write_and_commit(repo: &Path, files: &[(&str, &str)], message: &str) -> String {
    for (rel, content) in files {
        let path = repo.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }

        fs::write(&path, content).expect("write");
    }
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "--allow-empty", "-m", message]);
    git(repo, &["rev-parse", "HEAD"])
}

pub fn approved_recipe_yaml(seed: &str, profile: &str) -> String {
    format!(
        "schema_version: 1\nname: orders-db\nprofile_name: {profile}\nplatform: linux/amd64\ndependency_inputs:\n  - deps.lock\nprepare_steps:\n  - kind: seed_fixture\n    target: fixtures/orders.sqlite\n    schema_path: fixtures/schema.sql\n    seed_path: fixtures/seed.sql\nservices:\n  - name: orders-sqlite\n    kind: sqlite\n    readiness_probe: fixtures/orders.sqlite\n    readiness_timeout_seconds: 15\nseed: {seed}\ntemplate_ttl_seconds: 3600\n"
    )
}

pub fn sample_execution(remote_enabled: bool, max_concurrent: u32) -> Execution {
    Execution {
        enabled: true,
        allowed_profiles: vec!["orders-check".into()],
        profiles: BTreeMap::from([(
            "orders-check".into(),
            ExecutionProfile {
                image: TEST_IMAGE.into(),
                executable: "/usr/local/bin/orders-check".into(),
                args: vec![ProfileArg::Literal("--mode=verify".into())],
                timeout_seconds: 60,
                report: Some(CiFormat::RuntimeObservation),
                memory_mb: 512,
                cpu_millis: 1000,
                pids: 64,
                compare_base: true,
                structured_observations: true,
                seed: Some("orders-seed-v1".into()),
                stability: None,
                expectations: Vec::new(),
                typed_checks: None,
                environment_recipe: Some("orders-db".into()),
                platform: Some("linux/amd64".into()),
            },
        )]),
        max_kept_checks_per_review: None,
        max_kept_check_seconds: None,
        remote_dispatch: remote_enabled.then(|| {
            Box::new(RemoteDispatchSettings {
                enabled: true,
                lease_seconds: 60,
                assignment_timeout_seconds: 300,
                max_attempts: 2,
                max_concurrent_per_tenant: max_concurrent,
                max_dispatches_per_run: 16,
                max_result_bytes: 65_536,
                template_ttl_seconds: 3600,
                worker_heartbeat_timeout_seconds: 90,
                fallback_to_local: false,
            })
        }),
    }
}

/// Real Git repository with an approved target-branch recipe, disposable SQLite schema + seed,
/// and a head branch modifying `src/pricing.txt` (representing a service behavior change).
pub struct FixtureRepo {
    pub _dir: TempDir,
    pub path: PathBuf,
    pub base_sha: String,
    pub head_sha: String,
}

impl FixtureRepo {
    pub fn new(head_price_cents: i64) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().to_path_buf();
        git(&path, &["init", "-q", "-b", "main"]);
        let base_sha = write_and_commit(
            &path,
            &[
                ("deps.lock", "sqlite=3.46.0\nservice=1.0.0\n"),
                (
                    "fixtures/schema.sql",
                    "CREATE TABLE orders (id INTEGER PRIMARY KEY, total_cents INTEGER NOT NULL);",
                ),
                (
                    "fixtures/seed.sql",
                    "INSERT INTO orders (id, total_cents) VALUES (1, 1000), (2, 2500);",
                ),
                (
                    ".sych/environments/orders-db.yaml",
                    &approved_recipe_yaml("orders-seed-v1", "orders-check"),
                ),
                ("src/pricing.txt", "1000\n"),
            ],
            "base target branch with approved recipe",
        );
        git(&path, &["checkout", "-q", "-b", "feature"]);
        let head_sha = write_and_commit(
            &path,
            &[("src/pricing.txt", &format!("{head_price_cents}\n"))],
            "head change",
        );
        Self {
            _dir: dir,
            path,
            base_sha,
            head_sha,
        }
    }

    pub fn snapshot(&self) -> LocalSnapshot {
        LocalSnapshot::capture(&SnapshotRequest {
            repo: &self.path,
            base: &self.base_sha,
            head: &self.head_sha,
            diff_base: Some(&self.base_sha),
            max_blob_bytes: 1 << 20,
        })
        .expect("capture snapshot")
    }
}

/// Live HTTP server + SQLite storage supporting two tenants (`tenant-a`, `tenant-b`).
pub struct TestServer {
    pub _dir: TempDir,
    pub app: Arc<App>,
    pub base_url: String,
    pub http: Client,
}

impl TestServer {
    pub async fn start(execution: Execution) -> Self {
        let dir = tempfile::tempdir().expect("store dir");
        let cfg = StoreConfig {
            database: Database::Sqlite(dir.path().join("sych.db")),
            artifacts: dir.path().join("artifacts"),
        };
        Storage::migrate(&cfg).await.expect("migrate");
        let storage = Storage::open(&cfg).await.expect("open");

        let client_def = |name: &str, tenant: &str, role: &str, token: &str| {
            let api_client: ApiClient = serde_json::from_value(json!({
                "name": name,
                "tenant_id": tenant,
                "token_env": format!("{}_ENV", name.to_uppercase().replace('-', "_")),
                "role": role,
                "repositories": ["*"],
            }))
            .expect("api client");
            (api_client, Secret::new(token.to_owned()))
        };

        let app = Arc::new(App {
            storage,
            github: BTreeMap::new(),
            clients: vec![
                client_def("op-a", "tenant-a", "maintainer", OP_A_TOKEN),
                client_def("op-b", "tenant-b", "maintainer", OP_B_TOKEN),
                client_def("writer-a", "tenant-a", "writer", WRITER_A_TOKEN),
            ],
            metrics_allow: Vec::new(),
            counters: Counters::default(),
            engine: OnceLock::new(),
            artifacts: cfg.artifacts,
            now,
            public_base_url: None,
            oauth: BTreeMap::new(),
            ui_dir: None,
            config: None,
            budgets: Budgets::default(),
            execution,
            instances: Vec::new(),
            slack: None,
        });

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let app_clone = Arc::clone(&app);
        tokio::spawn(async move {
            let _ = axum::serve(listener, router(app_clone)).await;
        });

        Self {
            _dir: dir,
            app,
            base_url: format!("http://{addr}"),
            http: Client::new(),
        }
    }

    pub async fn register_worker(
        &self,
        op_token: &str,
        idem_key: &str,
        req: &RegisterWorkerRequest,
    ) -> RegisterWorkerResponse {
        let resp = self
            .http
            .post(format!("{}/v1/admin/workers", self.base_url))
            .bearer_auth(op_token)
            .header("Idempotency-Key", idem_key)
            .json(req)
            .send()
            .await
            .expect("register request");
        assert_eq!(resp.status(), 201, "register worker failed");
        resp.json().await.expect("register response")
    }

    pub async fn create_active_run(
        &self,
        tenant_id: &str,
        head_sha: &str,
        base_sha: &str,
    ) -> (i64, RunHandle, i64, i64) {
        let conn = StoreConn {
            tenant_id: tenant_id.to_owned(),
            connection_id: format!("gh-{tenant_id}"),
            provider_instance: "github.com".into(),
        };
        let repo_ref = RepositoryRef {
            external_id: format!("repo-{tenant_id}"),
            full_name: format!("{tenant_id}/orders"),
        };
        let event = WebhookEvent {
            event: "pull_request".into(),
            action: Some("opened".into()),
            repository: Some(repo_ref.clone()),
            installation_id: Some(42),
            change_numbers: vec![7],
            fork: false,
            sender: Some("dev".into()),
            signal: Some(ChangeSignal::Opened),
            comment_id: None,
            comment_created_at: None,
        };
        let digest = sha256(&canonical_json(&event).expect("json"));
        let delivery = format!("del-{tenant_id}-{}", RunId::new_v7());
        let admitted = self
            .app
            .storage
            .admit(&conn, &delivery, &digest, &event, true, now())
            .await
            .expect("admit");
        let intent_id = match admitted {
            Admitted::Stored { intents, .. } => intents[0],
            Admitted::Duplicate { .. } => panic!("unexpected duplicate"),
        };
        let change_id = self
            .app
            .storage
            .open_intents()
            .await
            .expect("intents")
            .into_iter()
            .find(|i| i.id == intent_id)
            .expect("admitted intent")
            .change_id;
        let inputs = RunInputs {
            head_sha: head_sha.to_owned(),
            base_sha: base_sha.to_owned(),
            base_ref: "main".into(),
            fork: false,
            trigger: Trigger::Manual {
                actor: "op".into(),
                deep: false,
            },
            publish: false,
            checks: false,
            targeted: Vec::new(),
            playground: false,
        };
        let handle = self
            .app
            .storage
            .generate(change_id, &inputs, now().as_second() + 600, 3, now())
            .await
            .expect("generate");
        let claim = self
            .app
            .storage
            .claim(&format!("ctrl-{tenant_id}"), 120, now())
            .await
            .expect("claim")
            .expect("job");
        (change_id, handle, claim.fence.job_id, claim.fence.epoch)
    }

    pub async fn claim_via_http(&self, worker_token: &str) -> ClaimAssignmentResponse {
        let resp = self
            .http
            .post(format!("{}/v1/worker/assignments/claim", self.base_url))
            .bearer_auth(worker_token)
            .json(&ClaimAssignmentRequest::default())
            .send()
            .await
            .expect("claim http");
        assert_eq!(resp.status(), 200, "claim status");
        resp.json().await.expect("claim json")
    }

    pub async fn submit_via_http(
        &self,
        worker_token: &str,
        envelope: &AssignmentResultEnvelope,
    ) -> reqwest::Response {
        self.http
            .post(format!(
                "{}/v1/worker/assignments/{}/result",
                self.base_url, envelope.assignment_id
            ))
            .bearer_auth(worker_token)
            .json(&SubmitAssignmentResultRequest {
                envelope: envelope.clone(),
            })
            .send()
            .await
            .expect("submit http")
    }
}

/// Executes one representative service check inside a fresh disposable trial workspace against
/// its own isolated SQLite copy: mutates the disposable DB (proving independent mutable state),
/// reads `src/pricing.txt`, and returns a structured runtime observation JSON report.
pub async fn run_orders_trial(
    cache: &TemplateCache,
    tenant_id: &str,
    access_scope: &str,
    snapshot: &LocalSnapshot,
    execution: &Execution,
    side: SourceSide,
    worker_tag: &str,
) -> (String, EnvironmentId, EnvironmentPrepMode, u64) {
    let profile = execution.profiles.get("orders-check").expect("profile");
    let recipe = load_approved_recipe(snapshot, "orders-db", "orders-check", execution)
        .expect("approved target recipe");
    let spec =
        resolve_environment_spec(snapshot, side, &recipe, "orders-check", profile).expect("spec");
    let prepared = cache
        .prepare_or_reuse(
            tenant_id,
            access_scope,
            &spec,
            &recipe,
            snapshot,
            &CleanFixturePreparer,
            now(),
        )
        .expect("prepare or reuse");
    let trial = cache
        .materialize_trial(&prepared, snapshot, side)
        .expect("materialize trial");

    // Mutate this trial's disposable SQLite copy exclusively; template & other workers stay clean.
    let db_path = trial.env_dir.join("fixtures/orders.sqlite");
    let price_text = fs::read_to_string(trial.workspace.join("src/pricing.txt"))
        .expect("pricing.txt")
        .trim()
        .to_owned();
    let price_cents: i64 = price_text.parse().expect("price int");

    let opts = SqliteConnectOptions::new()
        .filename(&db_path)
        .disable_statement_logging();
    let mut conn = SqliteConnection::connect_with(&opts)
        .await
        .expect("open trial sqlite");
    sqlx::query("INSERT INTO orders (id, total_cents) VALUES (99, $1)")
        .bind(price_cents)
        .execute(&mut conn)
        .await
        .expect("insert trial row");
    let row_count: i64 = sqlx::query("SELECT count(*) FROM orders")
        .fetch_one(&mut conn)
        .await
        .expect("count")
        .try_get(0)
        .expect("i64");
    let total_sum: i64 = sqlx::query("SELECT sum(total_cents) FROM orders")
        .fetch_one(&mut conn)
        .await
        .expect("sum")
        .try_get(0)
        .expect("i64");
    conn.close().await.expect("close");

    // Each trial must start from the exact 2 seeded rows and finish with 3 rows (never polluted).
    assert_eq!(
        row_count, 3,
        "worker {worker_tag} must see an unpolluted 2-row template before adding its own row"
    );

    let report = json!({
        "schema_version": SchemaVersion,
        "scenario_id": "orders-check",
        "observations": [{
            "id": "orders-total",
            "exit_code": 0,
            "scalars": {
                "row_count": row_count,
                "total_cents": total_sum
            },
            "events": ["db_ready", "order_inserted"]
        }]
    });
    let env_id = trial.environment_id.clone();
    let mode = trial.prep_mode;
    let prep_ms = trial.prep_duration_ms;
    let trial_root = trial.root.clone();
    drop(trial);
    assert!(
        !trial_root.exists(),
        "dropping trial workspace must discard mutable state"
    );
    (report.to_string(), env_id, mode, prep_ms)
}

pub fn sample_oid(hex_digit: char) -> GitObjectId {
    format!("sha1:{}", repeat_n(hex_digit, 40).collect::<String>())
        .parse()
        .expect("oid")
}
