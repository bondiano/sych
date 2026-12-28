//! AC5: Existing local execution path works cleanly without any worker pool configured;
//! unavailable remote capacity surfaces explicit gap when enabled; plus two-worker pilot
//! benchmark measuring cold prep, warm reuse, queue wait, and end-to-end latency vs local.

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use sych_adapters::execution::{
    DispatchedRunner, IsolatedRunner, SideRunOutput, SideRunRequest, TemplateCache,
    run_profiles_with_runner,
};
use sych_adapters::git::LocalSnapshot;
use sych_app::server::runtime_workers::{DispatchContext, StorageDispatcher};
use sych_core::api::RegisterWorkerRequest;
use sych_core::config::Execution;
use sych_core::runtime_dispatch::AssignmentResultEnvelope;
use sych_core::runtime_env::EnvironmentPrepMode;
use sych_core::{Redactor, SchemaVersion};
use tokio::runtime::{Builder, Handle};
use tokio::sync::Mutex;
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::sleep;

use super::helpers::{
    FixtureRepo, OP_A_TOKEN, TestServer, lock_clock, run_orders_trial, sample_execution,
};

struct LocalSqliteRunner {
    cache: Arc<TemplateCache>,
    exec: Execution,
}

impl IsolatedRunner for LocalSqliteRunner {
    fn run_side(&self, req: &SideRunRequest<'_>) -> Result<SideRunOutput, String> {
        let cache = Arc::clone(&self.cache);
        let exec = self.exec.clone();
        let snap = req.snapshot.clone_handle();
        let side = req.side;
        let (stdout, _, _, _) = thread::spawn(move || {
            let rt = Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("rt");
            rt.block_on(run_orders_trial(
                &cache,
                "local",
                "repo:local/orders",
                &snap,
                &exec,
                side,
                "local",
            ))
        })
        .join()
        .expect("join");
        Ok(SideRunOutput {
            stdout,
            exit: None,
            left_out: 0,
            artifacts: Vec::new(),
        })
    }
}

type TrialMetrics = Arc<Mutex<Vec<(&'static str, EnvironmentPrepMode, u64, u64)>>>;

fn spawn_pilot_worker(
    srv: Arc<TestServer>,
    snap: Arc<LocalSnapshot>,
    exec: Execution,
    cache: Arc<TemplateCache>,
    metrics: TrialMetrics,
    token: String,
    tag: &'static str,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            if let Some(c) = srv.claim_via_http(&token).await.claimed {
                let exec_start = Instant::now();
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
                let exec_ms = u64::try_from(exec_start.elapsed().as_millis()).unwrap_or(0);
                metrics
                    .lock()
                    .await
                    .push((tag, prep_mode, prep_ms, exec_ms));
                let env = AssignmentResultEnvelope {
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
                    exec_duration_ms: exec_ms,
                };
                assert_eq!(srv.submit_via_http(&token, &env).await.status(), 200);
            } else {
                sleep(Duration::from_millis(5)).await;
            }
        }
    })
}

async fn run_remote_pass(
    srv: Arc<TestServer>,
    snap: Arc<LocalSnapshot>,
    exec: Execution,
    ctx: DispatchContext,
) -> u128 {
    let disp = Arc::new(StorageDispatcher::new(
        Arc::clone(&srv.app),
        Handle::current(),
        ctx,
    ));
    let runner = DispatchedRunner::new(disp, exec.clone(), Redactor::builtin().clone(), None);
    let t0 = Instant::now();
    let out = spawn_blocking(move || {
        run_profiles_with_runner(&snap, &exec, &[], Redactor::builtin(), &runner)
    })
    .await
    .expect("join");
    assert!(out.gaps.is_empty(), "{:?}", out.gaps);
    t0.elapsed().as_millis()
}

#[tokio::test]
async fn ac5_local_path_preserved_and_unavailable_capacity_gap() {
    let _guard = lock_clock().await;
    let repo = FixtureRepo::new(1750);
    let snap = Arc::new(repo.snapshot());

    // Local path works with zero worker pool configured.
    let local_exec = sample_execution(false, 8);
    assert!(local_exec.remote_dispatch.is_none());
    let local_cache = Arc::new(TemplateCache::new(
        tempfile::tempdir().expect("cache").path().to_path_buf(),
    ));
    let runner = LocalSqliteRunner {
        cache: local_cache,
        exec: local_exec.clone(),
    };
    let out = run_profiles_with_runner(&snap, &local_exec, &[], Redactor::builtin(), &runner);
    assert!(out.gaps.is_empty(), "{:?}", out.gaps);
    assert_eq!(out.facts.len(), 2);

    // Remote dispatch enabled with zero registered workers surfaces REMOTE_CAPACITY_UNAVAILABLE.
    let remote_exec = sample_execution(true, 8);
    let srv = Arc::new(TestServer::start(remote_exec.clone()).await);
    let (change_id, run, job_id, job_epoch) = srv
        .create_active_run("tenant-a", &repo.head_sha, &repo.base_sha)
        .await;
    let disp = Arc::new(StorageDispatcher::new(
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
            settings: (**remote_exec.remote_dispatch.as_ref().expect("remote")).clone(),
            poll_interval: Duration::from_millis(5),
        },
    ));
    let empty_runner =
        DispatchedRunner::new(disp, remote_exec.clone(), Redactor::builtin().clone(), None);
    let snap_c = Arc::clone(&snap);
    let no_cap = spawn_blocking(move || {
        run_profiles_with_runner(
            &snap_c,
            &remote_exec,
            &[],
            Redactor::builtin(),
            &empty_runner,
        )
    })
    .await
    .expect("join");
    assert!(
        no_cap
            .gaps
            .iter()
            .any(|g| g.code == "REMOTE_CAPACITY_UNAVAILABLE")
    );
}

fn measure_local_cold_and_warm(snap: &LocalSnapshot) -> (u128, u128) {
    let local_exec = sample_execution(false, 8);
    let local_dir = tempfile::tempdir().expect("local cache");
    let local_runner = LocalSqliteRunner {
        cache: Arc::new(TemplateCache::new(local_dir.path().to_path_buf())),
        exec: local_exec.clone(),
    };
    let t0 = Instant::now();
    let cold = run_profiles_with_runner(snap, &local_exec, &[], Redactor::builtin(), &local_runner);
    assert_eq!(cold.gaps, Vec::new());
    let local_cold_ms = t0.elapsed().as_millis();
    let t1 = Instant::now();
    let warm = run_profiles_with_runner(snap, &local_exec, &[], Redactor::builtin(), &local_runner);
    assert_eq!(warm.gaps, Vec::new());
    (local_cold_ms, t1.elapsed().as_millis())
}

#[tokio::test]
async fn ac5_two_worker_pilot_benchmark() {
    let _guard = lock_clock().await;
    let repo = FixtureRepo::new(1750);
    let snap = Arc::new(repo.snapshot());
    let (local_cold_ms, local_warm_ms) = measure_local_cold_and_warm(&snap);

    let remote_exec = sample_execution(true, 8);
    let srv = Arc::new(TestServer::start(remote_exec.clone()).await);
    let (change_id, run, job_id, job_epoch) = srv
        .create_active_run("tenant-a", &repo.head_sha, &repo.base_sha)
        .await;
    let reg = |name: &str| RegisterWorkerRequest {
        name: name.into(),
        profiles: vec!["orders-check".into()],
        platforms: vec!["linux/amd64".into()],
        capacity: 1,
    };
    let w1 = srv
        .register_worker(OP_A_TOKEN, "pilot-w1", &reg("pilot-worker-1"))
        .await;
    let w2 = srv
        .register_worker(OP_A_TOKEN, "pilot-w2", &reg("pilot-worker-2"))
        .await;
    let pilot_dir = tempfile::tempdir().expect("pilot cache");
    let pilot_cache = Arc::new(TemplateCache::new(pilot_dir.path().to_path_buf()));
    let metrics: TrialMetrics = Arc::new(Mutex::new(Vec::new()));

    let p1 = spawn_pilot_worker(
        Arc::clone(&srv),
        Arc::clone(&snap),
        remote_exec.clone(),
        Arc::clone(&pilot_cache),
        Arc::clone(&metrics),
        w1.token,
        "pilot-worker-1",
    );
    let p2 = spawn_pilot_worker(
        Arc::clone(&srv),
        Arc::clone(&snap),
        remote_exec.clone(),
        Arc::clone(&pilot_cache),
        Arc::clone(&metrics),
        w2.token,
        "pilot-worker-2",
    );

    let ctx = DispatchContext {
        tenant_id: "tenant-a".into(),
        access_scope: run.partition.access_scope.clone(),
        run_id: run.id,
        change_id: Some(change_id),
        generation: run.generation,
        parent_job_id: Some(job_id),
        parent_lease_epoch: job_epoch,
        settings: (**remote_exec.remote_dispatch.as_ref().expect("remote")).clone(),
        poll_interval: Duration::from_millis(5),
    };
    let remote_cold_ms = run_remote_pass(
        Arc::clone(&srv),
        Arc::clone(&snap),
        remote_exec.clone(),
        ctx.clone(),
    )
    .await;
    let remote_warm_ms = run_remote_pass(srv, snap, remote_exec, ctx).await;
    p1.abort();
    p2.abort();

    let recorded = metrics.lock().await;
    assert_eq!(recorded.len(), 4);
    assert!(
        recorded
            .iter()
            .any(|(_, mode, _, _)| *mode == EnvironmentPrepMode::ColdPrepared)
    );
    assert!(
        recorded
            .iter()
            .any(|(_, mode, _, _)| *mode == EnvironmentPrepMode::WarmReused)
    );
    let summary = json!({
        "local_cold_e2e_ms": local_cold_ms,
        "local_warm_e2e_ms": local_warm_ms,
        "remote_2worker_cold_e2e_ms": remote_cold_ms,
        "remote_2worker_warm_e2e_ms": remote_warm_ms,
        "trials": recorded.len(),
    });
    eprintln!("PILOT_METRICS={summary}");
}
