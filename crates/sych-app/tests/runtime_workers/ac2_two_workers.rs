//! AC2: Two isolated workers execute the same scenario on separate base and head instances
//! with a shared `EnvironmentId` and independent mutable disposable databases; incompatible
//! environments are never compared and surface an explicit coverage gap.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection, Row, SqliteConnection};
use sych_adapters::execution::{
    CleanFixturePreparer, DispatchedRunner, IsolatedRunner, SideRunOutput, SideRunRequest,
    TemplateCache, load_approved_recipe, resolve_environment_spec, run_profiles_with_runner,
};
use sych_adapters::git::LocalSnapshot;
use sych_app::server::runtime_workers::{DispatchContext, StorageDispatcher};
use sych_core::api::RegisterWorkerRequest;
use sych_core::config::{CheckRequest, Execution};
use sych_core::runtime_dispatch::AssignmentResultEnvelope;
use sych_core::runtime_env::EnvironmentPrepMode;
use sych_core::runtime_obs::ObservationComparisonStatus;
use sych_core::{Redactor, SchemaVersion, SourceSide};
use tokio::runtime::Handle;
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::sleep;

use super::helpers::{
    FixtureRepo, OP_A_TOKEN, TestServer, lock_clock, now, run_orders_trial, sample_execution,
    write_and_commit,
};

struct LocalStubRunner;

impl IsolatedRunner for LocalStubRunner {
    fn run_side(&self, _req: &SideRunRequest<'_>) -> Result<SideRunOutput, String> {
        Ok(SideRunOutput {
            stdout: json!({
                "schema_version": 1,
                "scenario_id": "orders-check",
                "observations": [{
                    "id": "orders-total",
                    "exit_code": 0,
                    "scalars": {"total_cents": 4500},
                    "events": []
                }]
            })
            .to_string(),
            exit: None,
            left_out: 0,
            artifacts: Vec::new(),
        })
    }
}

fn spawn_test_worker(
    srv: Arc<TestServer>,
    snap: Arc<LocalSnapshot>,
    exec: Execution,
    cache: Arc<TemplateCache>,
    token: String,
    tag: &'static str,
) -> JoinHandle<Vec<SourceSide>> {
    tokio::spawn(async move {
        let mut handled = Vec::new();
        for _ in 0..80 {
            if let Some(c) = srv.claim_via_http(&token).await.claimed {
                let (stdout, env_id, prep_mode, prep_ms) = run_orders_trial(
                    &cache,
                    "tenant-a",
                    &c.assignment.access_scope,
                    &snap,
                    &exec,
                    c.payload.side,
                    tag,
                )
                .await;
                let envelope = AssignmentResultEnvelope {
                    schema_version: SchemaVersion,
                    assignment_id: c.assignment.assignment_id,
                    worker_id: c.assignment.worker_id.expect("worker"),
                    lease_epoch: c.assignment.lease_epoch,
                    generation: c.assignment.generation,
                    side: c.assignment.side,
                    commit_oid: c.assignment.commit_oid.clone(),
                    scenario_id: c.assignment.scenario_id.clone(),
                    profile_name: c.assignment.profile_name.clone(),
                    environment_id: env_id,
                    input_digest: c.assignment.input_digest.clone(),
                    stdout,
                    exit: None,
                    left_out: 0,
                    prep_mode,
                    prep_duration_ms: prep_ms,
                    exec_duration_ms: 5,
                };
                let resp = srv.submit_via_http(&token, &envelope).await;
                assert_eq!(resp.status(), 200, "worker {tag} result submit");
                handled.push(c.assignment.side);
            } else {
                sleep(Duration::from_millis(10)).await;
            }
        }
        handled
    })
}

#[tokio::test]
async fn ac2_two_workers_execute_base_and_head_on_independent_disposable_state() {
    let _guard = lock_clock().await;
    let repo = FixtureRepo::new(1500);
    let snap = Arc::new(repo.snapshot());
    let exec = sample_execution(true, 8);
    let srv = Arc::new(TestServer::start(exec.clone()).await);

    let reg = |name: &str| RegisterWorkerRequest {
        name: name.into(),
        profiles: vec!["orders-check".into()],
        platforms: vec!["linux/amd64".into()],
        capacity: 1,
    };
    let w1 = srv
        .register_worker(OP_A_TOKEN, "reg-w1", &reg("worker-alpha"))
        .await;
    let w2 = srv
        .register_worker(OP_A_TOKEN, "reg-w2", &reg("worker-beta"))
        .await;

    let (change_id, run, job_id, job_epoch) = srv
        .create_active_run("tenant-a", &repo.head_sha, &repo.base_sha)
        .await;
    let cache_dir = tempfile::tempdir().expect("worker cache");
    let cache = Arc::new(TemplateCache::new(cache_dir.path().to_path_buf()));

    let t1 = spawn_test_worker(
        Arc::clone(&srv),
        Arc::clone(&snap),
        exec.clone(),
        Arc::clone(&cache),
        w1.token,
        "worker-alpha",
    );
    let t2 = spawn_test_worker(
        Arc::clone(&srv),
        Arc::clone(&snap),
        exec.clone(),
        Arc::clone(&cache),
        w2.token,
        "worker-beta",
    );

    let dispatcher = Arc::new(StorageDispatcher::new(
        Arc::clone(&srv.app),
        Handle::current(),
        DispatchContext {
            tenant_id: "tenant-a".into(),
            access_scope: run.partition.access_scope.clone(),
            run_id: run.id,
            change_id: Some(change_id),
            generation: run.generation,
            parent_job_id: Some(job_id),
            parent_lease_epoch: job_epoch,
            settings: (**exec.remote_dispatch.as_ref().expect("remote")).clone(),
            poll_interval: Duration::from_millis(10),
        },
    ));
    let runner = DispatchedRunner::new(dispatcher, exec.clone(), Redactor::builtin().clone(), None);
    let snap_for_run = Arc::clone(&snap);
    let exec_for_run = exec.clone();
    let outcome = spawn_blocking(move || {
        run_profiles_with_runner(
            &snap_for_run,
            &exec_for_run,
            &[CheckRequest {
                profile: "orders-check".into(),
                params: BTreeMap::new(),
            }],
            Redactor::builtin(),
            &runner,
        )
    })
    .await
    .expect("join runner");

    t1.abort();
    t2.abort();

    assert!(
        outcome.gaps.is_empty(),
        "unexpected gaps: {:?}",
        outcome.gaps
    );
    assert_eq!(outcome.facts.len(), 2);
    let cmp = &outcome.comparisons[0];
    assert_eq!(cmp.status, ObservationComparisonStatus::Changed);
    assert_eq!(
        cmp.base_identity
            .as_ref()
            .expect("base id")
            .environment_digest,
        cmp.head_identity
            .as_ref()
            .expect("head id")
            .environment_digest,
    );

    assert_template_unmutated(&cache, &snap, &exec, &run.partition.access_scope).await;
}

async fn assert_template_unmutated(
    cache: &TemplateCache,
    snap: &LocalSnapshot,
    exec: &Execution,
    scope: &str,
) {
    let profile = exec.profiles.get("orders-check").expect("profile");
    let recipe = load_approved_recipe(snap, "orders-db", "orders-check", exec).expect("recipe");
    let spec = resolve_environment_spec(snap, SourceSide::Head, &recipe, "orders-check", profile)
        .expect("spec");
    let warm = cache
        .prepare_or_reuse(
            "tenant-a",
            scope,
            &spec,
            &recipe,
            snap,
            &CleanFixturePreparer,
            now(),
        )
        .expect("warm template");
    assert_eq!(warm.mode, EnvironmentPrepMode::WarmReused);
    let opts = SqliteConnectOptions::new()
        .filename(warm.template_dir.join("fixtures/orders.sqlite"))
        .disable_statement_logging();
    let mut conn = SqliteConnection::connect_with(&opts).await.expect("open");
    let rows: i64 = sqlx::query("SELECT count(*) FROM orders")
        .fetch_one(&mut conn)
        .await
        .expect("count")
        .try_get(0)
        .expect("i64");
    conn.close().await.expect("close");
    assert_eq!(rows, 2, "cached template stays clean after worker trials");
}

#[tokio::test]
async fn ac2_incompatible_environments_are_never_compared() {
    let _guard = lock_clock().await;
    let exec = sample_execution(true, 8);
    let mut incompat_repo = FixtureRepo::new(1500);
    incompat_repo.head_sha = write_and_commit(
        &incompat_repo.path,
        &[("deps.lock", "sqlite=3.99.0-incompatible\n")],
        "incompatible dependency update",
    );
    let incompat_snap = incompat_repo.snapshot();
    let out = run_profiles_with_runner(
        &incompat_snap,
        &exec,
        &[CheckRequest {
            profile: "orders-check".into(),
            params: BTreeMap::new(),
        }],
        Redactor::builtin(),
        &LocalStubRunner,
    );
    assert!(
        out.gaps
            .iter()
            .any(|g| g.code == "ENVIRONMENT_INCOMPATIBLE")
    );
    assert_eq!(
        out.comparisons[0].status,
        ObservationComparisonStatus::Incomplete
    );
    assert_eq!(out.comparisons[0].diffs, Vec::new());
}
