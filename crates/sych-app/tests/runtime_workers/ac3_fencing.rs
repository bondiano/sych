//! AC3: Worker loss + reaping, duplicate delivery, cancellation, and superseding push leave at
//! most one accepted result per assignment; late workers cannot overwrite newer evidence;
//! expired resources are reclaimed.

use sych_core::api::{
    ClaimedAssignment, RegisterWorkerRequest, RenewAssignmentRequest, RenewAssignmentResponse,
};
use sych_core::config::Retention;
use sych_core::runtime_dispatch::{
    AssignmentPayload, AssignmentResources, AssignmentResultEnvelope, AssignmentState,
    CheckAssignment,
};
use sych_core::runtime_env::EnvironmentPrepMode;
use sych_core::schedule::{RunInputs, Trigger};
use sych_core::{EnvironmentId, RunId, SchemaVersion, SourceSide, sha256};
use sych_storage::{EnqueueAssignmentOutcome, NewAssignment, RunHandle};

use super::helpers::{
    FixtureRepo, OP_A_TOKEN, TEST_IMAGE, TestServer, advance, lock_clock, now, sample_execution,
    sample_oid,
};

async fn enqueue_scenario(
    srv: &TestServer,
    change_id: i64,
    run_id: RunId,
    generation: u64,
    parent_job: (i64, i64),
    scenario: &str,
) -> CheckAssignment {
    let head = sample_oid('a');
    let env_id = EnvironmentId(sha256(b"env-ac3"));
    let input_digest = sha256(scenario.as_bytes());
    let payload = AssignmentPayload {
        profile_name: "orders-check".into(),
        image: TEST_IMAGE.into(),
        argv: vec!["/usr/local/bin/orders-check".into()],
        label: scenario.into(),
        side: SourceSide::Head,
        commit_oid: head.clone(),
        scenario_id: scenario.into(),
        environment_id: env_id.clone(),
        input_digest: input_digest.clone(),
        platform: "linux/amd64".into(),
        recipe_name: Some("orders-db".into()),
        seed: Some("s1".into()),
        env: Vec::new(),
        resources: AssignmentResources {
            memory_mb: 512,
            cpu_millis: 1000,
            pids: 64,
            timeout_seconds: 60,
        },
        spec: None,
        typed_checks: None,
    };
    match srv
        .app
        .storage
        .enqueue_assignment(
            &NewAssignment {
                tenant_id: "tenant-a",
                access_scope: "repo:tenant-a/orders",
                run_id,
                change_id: Some(change_id),
                generation,
                parent_job_id: Some(parent_job.0),
                parent_lease_epoch: parent_job.1,
                side: SourceSide::Head,
                commit_oid: &head,
                scenario_id: scenario,
                profile_name: "orders-check",
                platform: "linux/amd64",
                environment_id: &env_id,
                input_digest: &input_digest,
                seed: Some("s1"),
                payload: &payload,
                deadline: now().as_second() + 300,
                max_attempts: 2,
                max_concurrent_per_tenant: 8,
                max_dispatches_per_run: 16,
            },
            now(),
        )
        .await
        .expect("enqueue")
    {
        EnqueueAssignmentOutcome::Enqueued(a) => *a,
        other => panic!("expected enqueued, got {other:?}"),
    }
}

fn make_envelope(c: &ClaimedAssignment, stdout: &str) -> AssignmentResultEnvelope {
    AssignmentResultEnvelope {
        schema_version: SchemaVersion,
        assignment_id: c.assignment.assignment_id,
        worker_id: c.assignment.worker_id.expect("worker"),
        lease_epoch: c.assignment.lease_epoch,
        generation: c.assignment.generation,
        side: c.assignment.side,
        commit_oid: c.assignment.commit_oid.clone(),
        scenario_id: c.assignment.scenario_id.clone(),
        profile_name: c.assignment.profile_name.clone(),
        environment_id: c.assignment.environment_id.clone(),
        input_digest: c.assignment.input_digest.clone(),
        stdout: stdout.into(),
        exit: None,
        left_out: 0,
        prep_mode: EnvironmentPrepMode::WarmReused,
        prep_duration_ms: 1,
        exec_duration_ms: 5,
    }
}

#[tokio::test]
async fn ac3_worker_loss_reap_and_duplicate_delivery_leave_at_most_one_result() {
    let _guard = lock_clock().await;
    let repo = FixtureRepo::new(1200);
    let srv = TestServer::start(sample_execution(true, 8)).await;
    let reg = |name: &str| RegisterWorkerRequest {
        name: name.into(),
        profiles: vec!["orders-check".into()],
        platforms: vec!["linux/amd64".into()],
        capacity: 2,
    };
    let w1 = srv.register_worker(OP_A_TOKEN, "ac3-w1", &reg("w1")).await;
    let w2 = srv.register_worker(OP_A_TOKEN, "ac3-w2", &reg("w2")).await;
    let (change_id, run1, job_id, job_epoch) = srv
        .create_active_run("tenant-a", &repo.head_sha, &repo.base_sha)
        .await;

    let a1 = enqueue_scenario(
        &srv,
        change_id,
        run1.id,
        run1.generation,
        (job_id, job_epoch),
        "s1",
    )
    .await;
    let c1 = srv.claim_via_http(&w1.token).await.claimed.expect("w1");
    assert_eq!(c1.assignment.assignment_id, a1.assignment_id);

    advance(65);
    let reaped = srv.app.storage.reap_assignments(now()).await.expect("reap");
    assert_eq!(reaped.requeued, 1);

    let c2 = srv.claim_via_http(&w2.token).await.claimed.expect("w2");
    assert!(c2.assignment.lease_epoch > c1.assignment.lease_epoch);

    assert_eq!(
        srv.submit_via_http(&w2.token, &make_envelope(&c2, "winner-evidence"))
            .await
            .status(),
        200
    );
    assert_eq!(
        srv.submit_via_http(&w2.token, &make_envelope(&c2, "duplicate-overwrite"))
            .await
            .status(),
        409
    );
    assert_eq!(
        srv.submit_via_http(&w1.token, &make_envelope(&c1, "stale-worker-1"))
            .await
            .status(),
        409
    );

    let snap = srv
        .app
        .storage
        .get_assignment("tenant-a", a1.assignment_id)
        .await
        .expect("get")
        .expect("row");
    assert_eq!(snap.assignment.state, AssignmentState::Accepted);
    assert_eq!(snap.result.expect("result").stdout, "winner-evidence");
}

#[tokio::test]
async fn ac3_superseding_push_cancellation_and_retention_reclamation() {
    let _guard = lock_clock().await;
    let repo = FixtureRepo::new(1200);
    let srv = TestServer::start(sample_execution(true, 8)).await;
    let w1 = srv
        .register_worker(
            OP_A_TOKEN,
            "ac3-sup-w1",
            &RegisterWorkerRequest {
                name: "w1".into(),
                profiles: vec!["orders-check".into()],
                platforms: vec!["linux/amd64".into()],
                capacity: 2,
            },
        )
        .await;
    let (change_id, run1, job_id, job_epoch) = srv
        .create_active_run("tenant-a", &repo.head_sha, &repo.base_sha)
        .await;

    let a2 = enqueue_scenario(
        &srv,
        change_id,
        run1.id,
        run1.generation,
        (job_id, job_epoch),
        "sup",
    )
    .await;
    let c_sup = srv.claim_via_http(&w1.token).await.claimed.expect("w1");

    let run2 = supersede_change(&srv, change_id, &repo.base_sha).await;
    assert!(run2.generation > run1.generation);

    let renew_resp: RenewAssignmentResponse = srv
        .http
        .post(format!(
            "{}/v1/worker/assignments/{}/renew",
            srv.base_url, a2.assignment_id
        ))
        .bearer_auth(&w1.token)
        .json(&RenewAssignmentRequest {
            lease_epoch: c_sup.assignment.lease_epoch,
            lease_seconds: Some(60),
        })
        .send()
        .await
        .expect("renew")
        .json()
        .await
        .expect("json");
    assert!(!renew_resp.renewed);
    assert_eq!(
        srv.submit_via_http(&w1.token, &make_envelope(&c_sup, "late-superseded"))
            .await
            .status(),
        409
    );

    let a3 = enqueue_scenario(
        &srv,
        change_id,
        run2.id,
        run2.generation,
        (job_id, job_epoch),
        "cancel",
    )
    .await;
    srv.app
        .storage
        .cancel_change(change_id, "PR closed", now())
        .await
        .expect("cancel");
    let a3_snap = srv
        .app
        .storage
        .get_assignment("tenant-a", a3.assignment_id)
        .await
        .expect("get a3")
        .expect("a3");
    assert_eq!(a3_snap.assignment.state, AssignmentState::Cancelled);

    advance(31 * 86_400);
    let pruned = srv
        .app
        .storage
        .prune_records(now(), &Retention::default(), false)
        .await
        .expect("prune");
    let assign_pruned = pruned
        .iter()
        .find(|p| p.table == "check_assignments")
        .expect("check_assignments rule");
    assert!(assign_pruned.rows >= 2);
}

async fn supersede_change(srv: &TestServer, change_id: i64, base_sha: &str) -> RunHandle {
    srv.app
        .storage
        .generate(
            change_id,
            &RunInputs {
                head_sha: "b".repeat(40),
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
            },
            now().as_second() + 600,
            3,
            now(),
        )
        .await
        .expect("supersede")
}
