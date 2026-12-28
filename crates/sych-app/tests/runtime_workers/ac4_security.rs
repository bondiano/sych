//! AC4: Cross-tenant access denial, worker/profile revocation, draining, fork refusal,
//! quota & payload resource limits, credential/artifact isolation, and proof that neither PR
//! text nor a PR-modified recipe can authorize execution.

use sych_adapters::execution::{load_approved_recipe, refused_for_fork};
use sych_core::api::{
    DrainWorkerRequest, RegisterWorkerRequest, RevokeWorkerRequest, RevokeWorkerResponse,
};
use sych_core::config::Execution;
use sych_core::runtime_dispatch::{
    AssignmentPayload, AssignmentResources, AssignmentResultEnvelope, AssignmentState,
    CheckAssignment, WorkerStatus, assert_no_control_plane_secrets,
};
use sych_core::runtime_env::EnvironmentPrepMode;
use sych_core::{
    EnvironmentId, GitObjectId, Redactor, RunId, SchemaVersion, Sha256Digest, SourceSide, WorkerId,
    sha256,
};
use sych_storage::{EnqueueAssignmentOutcome, NewAssignment};

use super::helpers::{
    FixtureRepo, OP_A_TOKEN, OP_B_TOKEN, TEST_IMAGE, TestServer, WRITER_A_TOKEN, lock_clock, now,
    sample_execution, sample_oid, write_and_commit,
};

fn build_payload(
    oid: &GitObjectId,
    env_id: &EnvironmentId,
    input_digest: &Sha256Digest,
) -> AssignmentPayload {
    AssignmentPayload {
        profile_name: "orders-check".into(),
        image: TEST_IMAGE.into(),
        argv: vec!["/usr/local/bin/orders-check".into()],
        label: "orders-check".into(),
        side: SourceSide::Head,
        commit_oid: oid.clone(),
        scenario_id: "orders-check".into(),
        environment_id: env_id.clone(),
        input_digest: input_digest.clone(),
        platform: "linux/amd64".into(),
        recipe_name: Some("orders-db".into()),
        seed: None,
        env: Vec::new(),
        resources: AssignmentResources {
            memory_mb: 512,
            cpu_millis: 1000,
            pids: 64,
            timeout_seconds: 60,
        },
        spec: None,
        typed_checks: None,
    }
}

async fn enqueue_for_test(
    srv: &TestServer,
    run: (i64, RunId, u64, i64, i64),
    oid: &GitObjectId,
    env_id: &EnvironmentId,
    input_digest: &Sha256Digest,
    payload: &AssignmentPayload,
    max_concurrent: u32,
) -> EnqueueAssignmentOutcome {
    srv.app
        .storage
        .enqueue_assignment(
            &NewAssignment {
                tenant_id: "tenant-a",
                access_scope: "repo:tenant-a/orders",
                run_id: run.1,
                change_id: Some(run.0),
                generation: run.2,
                parent_job_id: Some(run.3),
                parent_lease_epoch: run.4,
                side: SourceSide::Head,
                commit_oid: oid,
                scenario_id: "orders-check",
                profile_name: "orders-check",
                platform: "linux/amd64",
                environment_id: env_id,
                input_digest,
                seed: None,
                payload,
                deadline: now().as_second() + 300,
                max_attempts: 2,
                max_concurrent_per_tenant: max_concurrent,
                max_dispatches_per_run: 16,
            },
            now(),
        )
        .await
        .expect("enqueue")
}

fn reg_req(name: &str, capacity: u32) -> RegisterWorkerRequest {
    RegisterWorkerRequest {
        name: name.into(),
        profiles: vec!["orders-check".into()],
        platforms: vec!["linux/amd64".into()],
        capacity,
    }
}

fn make_result_env(
    assignment: &CheckAssignment,
    worker_id: WorkerId,
    lease_epoch: i64,
    stdout: &str,
) -> AssignmentResultEnvelope {
    AssignmentResultEnvelope {
        schema_version: SchemaVersion,
        assignment_id: assignment.assignment_id,
        worker_id,
        lease_epoch,
        generation: assignment.generation,
        side: SourceSide::Head,
        commit_oid: assignment.commit_oid.clone(),
        scenario_id: "orders-check".into(),
        profile_name: "orders-check".into(),
        environment_id: assignment.environment_id.clone(),
        input_digest: assignment.input_digest.clone(),
        stdout: stdout.into(),
        exit: None,
        left_out: 0,
        prep_mode: EnvironmentPrepMode::WarmReused,
        prep_duration_ms: 0,
        exec_duration_ms: 1,
    }
}

#[tokio::test]
async fn ac4_cross_tenant_denial_quotas_and_payload_limits() {
    let _guard = lock_clock().await;
    let repo = FixtureRepo::new(1400);
    let srv = TestServer::start(sample_execution(true, 1)).await;

    let forbidden = srv
        .http
        .post(format!("{}/v1/admin/workers", srv.base_url))
        .bearer_auth(WRITER_A_TOKEN)
        .header("Idempotency-Key", "forbidden-1")
        .json(&reg_req("nope", 2))
        .send()
        .await
        .expect("req");
    assert_eq!(forbidden.status(), 403);

    let wa = srv
        .register_worker(OP_A_TOKEN, "reg-a", &reg_req("worker-a", 2))
        .await;
    let wb = srv
        .register_worker(OP_B_TOKEN, "reg-b", &reg_req("worker-b", 2))
        .await;

    assert_eq!(
        srv.http
            .get(format!("{}/v1/admin/workers", srv.base_url))
            .bearer_auth(&wa.token)
            .send()
            .await
            .expect("req")
            .status(),
        401
    );
    assert_eq!(
        srv.http
            .post(format!(
                "{}/v1/admin/workers/{}/revoke",
                srv.base_url, wa.worker.worker_id
            ))
            .bearer_auth(OP_B_TOKEN)
            .header("Idempotency-Key", "cross-rev")
            .json(&RevokeWorkerRequest {
                reason: "cross-tenant".into(),
            })
            .send()
            .await
            .expect("req")
            .status(),
        404
    );

    let (change_id, run_a, job_id, job_epoch) = srv
        .create_active_run("tenant-a", &repo.head_sha, &repo.base_sha)
        .await;
    let oid = sample_oid('c');
    let env_id = EnvironmentId(sha256(b"env-ac4"));
    let input_digest = sha256(b"in-ac4");
    let payload = build_payload(&oid, &env_id, &input_digest);
    let run_ctx = (change_id, run_a.id, run_a.generation, job_id, job_epoch);
    let a1 = match enqueue_for_test(&srv, run_ctx, &oid, &env_id, &input_digest, &payload, 1).await
    {
        EnqueueAssignmentOutcome::Enqueued(a) => *a,
        other => panic!("expected enqueued: {other:?}"),
    };
    assert!(matches!(
        enqueue_for_test(&srv, run_ctx, &oid, &env_id, &input_digest, &payload, 1).await,
        EnqueueAssignmentOutcome::TenantQuotaExceeded {
            active: 1,
            limit: 1
        }
    ));

    assert!(srv.claim_via_http(&wb.token).await.claimed.is_none());
    let claimed_a = srv.claim_via_http(&wa.token).await.claimed.expect("wa");
    let forged = make_result_env(
        &a1,
        wb.worker.worker_id,
        claimed_a.assignment.lease_epoch,
        "forged",
    );
    assert_eq!(srv.submit_via_http(&wb.token, &forged).await.status(), 404);
    let huge = make_result_env(
        &a1,
        wa.worker.worker_id,
        claimed_a.assignment.lease_epoch,
        &"x".repeat(70_000),
    );
    assert_eq!(srv.submit_via_http(&wa.token, &huge).await.status(), 413);
}

#[tokio::test]
async fn ac4_revocation_draining_secrets_fork_and_untrusted_pr_recipes() {
    let _guard = lock_clock().await;
    let repo = FixtureRepo::new(1400);
    let exec = sample_execution(true, 4);
    let srv = TestServer::start(exec.clone()).await;
    let wa = srv
        .register_worker(OP_A_TOKEN, "r1", &reg_req("wa", 1))
        .await;
    let wa2 = srv
        .register_worker(OP_A_TOKEN, "r2", &reg_req("wa2", 1))
        .await;
    let wa3 = srv
        .register_worker(OP_A_TOKEN, "r3", &reg_req("wa3", 1))
        .await;
    let (change_id, run_a, job_id, job_epoch) = srv
        .create_active_run("tenant-a", &repo.head_sha, &repo.base_sha)
        .await;
    let oid = sample_oid('d');
    let env_id = EnvironmentId(sha256(b"env-ac4b"));
    let input_digest = sha256(b"in-ac4b");
    let mut payload = build_payload(&oid, &env_id, &input_digest);
    let run_ctx = (change_id, run_a.id, run_a.generation, job_id, job_epoch);
    let a1 = match enqueue_for_test(&srv, run_ctx, &oid, &env_id, &input_digest, &payload, 4).await
    {
        EnqueueAssignmentOutcome::Enqueued(a) => *a,
        other => panic!("expected enqueued: {other:?}"),
    };
    let claimed = srv.claim_via_http(&wa.token).await.claimed.expect("wa");

    let rev: RevokeWorkerResponse = srv
        .http
        .post(format!(
            "{}/v1/admin/workers/{}/revoke",
            srv.base_url, wa.worker.worker_id
        ))
        .bearer_auth(OP_A_TOKEN)
        .header("Idempotency-Key", "rev-1")
        .json(&RevokeWorkerRequest {
            reason: "compromised".into(),
        })
        .send()
        .await
        .expect("revoke")
        .json()
        .await
        .expect("json");
    assert_eq!(rev.worker.status, WorkerStatus::Revoked);
    assert_eq!(rev.reclaimed_assignments, 1);

    let secret_text = "ok token=ghp_0123456789abcdefghijklmnopqrstuvwxyz";
    let env = make_result_env(
        &a1,
        wa.worker.worker_id,
        claimed.assignment.lease_epoch,
        secret_text,
    );
    assert_eq!(srv.submit_via_http(&wa.token, &env).await.status(), 403);

    assert_eq!(
        srv.http
            .post(format!(
                "{}/v1/admin/workers/{}/drain",
                srv.base_url, wa2.worker.worker_id
            ))
            .bearer_auth(OP_A_TOKEN)
            .header("Idempotency-Key", "drain-2")
            .json(&DrainWorkerRequest {
                reason: Some("upgrade".into()),
            })
            .send()
            .await
            .expect("drain")
            .status(),
        200
    );
    assert!(srv.claim_via_http(&wa2.token).await.claimed.is_none());

    let c3 = srv.claim_via_http(&wa3.token).await.claimed.expect("wa3");
    let env3 = make_result_env(
        &a1,
        wa3.worker.worker_id,
        c3.assignment.lease_epoch,
        secret_text,
    );
    assert_eq!(srv.submit_via_http(&wa3.token, &env3).await.status(), 200);
    let stored = srv
        .app
        .storage
        .get_assignment("tenant-a", a1.assignment_id)
        .await
        .expect("get")
        .expect("row");
    assert_eq!(stored.assignment.state, AssignmentState::Accepted);
    assert!(!stored.result.expect("r").stdout.contains("ghp_0123456789"));

    payload
        .env
        .push(("GITHUB_TOKEN".into(), "ghs_1234567890abcdef".into()));
    assert!(assert_no_control_plane_secrets(&payload, Redactor::builtin()).is_err());
    let fork_gaps = refused_for_fork(&exec, &[]);
    assert_eq!(fork_gaps.len(), 1);
    assert_eq!(fork_gaps[0].code, "EXECUTION_REFUSED");
    assert_untrusted_pr_recipes_rejected(&exec);
}

fn assert_untrusted_pr_recipes_rejected(exec: &Execution) {
    let mut pr_attack_repo = FixtureRepo::new(1000);
    pr_attack_repo.head_sha = write_and_commit(
        &pr_attack_repo.path,
        &[
            (
                ".sych/environments/orders-db.yaml",
                "schema_version: 1\nname: orders-db\nprofile_name: orders-check\nseed: hijacked\n",
            ),
            (
                ".sych/environments/pr-only.yaml",
                "schema_version: 1\nname: pr-only\nprofile_name: orders-check\nseed: evil\n",
            ),
        ],
        "PR tries to hijack approved recipe",
    );
    let snap = pr_attack_repo.snapshot();
    let loaded = load_approved_recipe(&snap, "orders-db", "orders-check", exec).expect("target");
    assert_eq!(loaded.seed.as_deref(), Some("orders-seed-v1"));
    assert!(load_approved_recipe(&snap, "pr-only", "orders-check", exec).is_err());

    let mut revoked_profile = exec.clone();
    revoked_profile.allowed_profiles.clear();
    assert!(load_approved_recipe(&snap, "orders-db", "orders-check", &revoked_profile).is_err());
}
