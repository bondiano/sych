//! Unit tests for remote check dispatch validation, incompatible environments, and secret isolation.

use super::*;
use crate::runtime_env::EnvironmentPrepMode;
use crate::{
    AssignmentId, EnvironmentId, GitObjectId, Redactor, RunId, SchemaVersion, SourceSide, WorkerId,
    sha256,
};

fn sample_oids() -> (GitObjectId, GitObjectId) {
    (
        "sha1:1111111111111111111111111111111111111111"
            .parse()
            .expect("oid"),
        "sha1:2222222222222222222222222222222222222222"
            .parse()
            .expect("oid"),
    )
}

fn sample_fixture() -> (
    WorkerRegistration,
    CheckAssignment,
    AssignmentResultEnvelope,
) {
    let worker_id = WorkerId::new_v7();
    let assignment_id = AssignmentId::new_v7();
    let (head, _) = sample_oids();
    let env_id = EnvironmentId(sha256(b"env-1"));
    let input = sha256(b"input-1");
    let worker = WorkerRegistration {
        worker_id,
        tenant_id: "tenant-a".into(),
        name: "worker-1".into(),
        profiles: vec!["orders-check".into()],
        platforms: vec!["linux/amd64".into()],
        capacity: 2,
        status: WorkerStatus::Active,
        last_heartbeat_at: 1000,
        created_by: "op".into(),
        created_at: 900,
        revoked_at: None,
        revoked_by: None,
        revoked_reason: None,
    };
    let assignment = CheckAssignment {
        schema_version: SchemaVersion,
        assignment_id,
        tenant_id: "tenant-a".into(),
        access_scope: "repo:o/r".into(),
        run_id: RunId::new_v7(),
        change_id: Some(7),
        generation: 2,
        parent_job_id: Some(11),
        parent_lease_epoch: 1,
        side: SourceSide::Head,
        commit_oid: head.clone(),
        scenario_id: "orders-check".into(),
        profile_name: "orders-check".into(),
        platform: "linux/amd64".into(),
        environment_id: env_id.clone(),
        input_digest: input.clone(),
        seed: Some("s1".into()),
        state: AssignmentState::Claimed,
        worker_id: Some(worker_id),
        lease_epoch: 3,
        lease_until: Some(1060),
        deadline: 1300,
        attempts: 1,
        max_attempts: 2,
        error: None,
        created_at: 1000,
        finished_at: None,
    };
    let envelope = AssignmentResultEnvelope {
        schema_version: SchemaVersion,
        assignment_id,
        worker_id,
        lease_epoch: 3,
        generation: 2,
        side: SourceSide::Head,
        commit_oid: head,
        scenario_id: "orders-check".into(),
        profile_name: "orders-check".into(),
        environment_id: env_id,
        input_digest: input,
        stdout: "{}".into(),
        exit: None,
        left_out: 0,
        prep_mode: EnvironmentPrepMode::WarmReused,
        prep_duration_ms: 4,
        exec_duration_ms: 12,
    };
    (worker, assignment, envelope)
}

#[test]
fn validates_matching_result_and_rejects_stale_mismatched_or_revoked() {
    let (worker, assignment, envelope) = sample_fixture();
    let ok_ctx = ResultValidationContext {
        assignment: &assignment,
        worker: &worker,
        envelope: &envelope,
        current_generation: Some(2),
        max_result_bytes: 1024,
        now: 1020,
    };
    validate_assignment_result(&ok_ctx).expect("valid envelope");

    let mut stale_epoch = envelope.clone();
    stale_epoch.lease_epoch = 2;
    assert!(matches!(
        validate_assignment_result(&ResultValidationContext {
            envelope: &stale_epoch,
            ..ok_ctx
        }),
        Err(EvidenceRejection::StaleLeaseEpoch { .. })
    ));

    assert!(matches!(
        validate_assignment_result(&ResultValidationContext {
            current_generation: Some(3),
            ..ok_ctx
        }),
        Err(EvidenceRejection::StaleGeneration { .. })
    ));

    let mut wrong_env = envelope.clone();
    wrong_env.environment_id = EnvironmentId(sha256(b"env-other"));
    assert!(matches!(
        validate_assignment_result(&ResultValidationContext {
            envelope: &wrong_env,
            ..ok_ctx
        }),
        Err(EvidenceRejection::EnvironmentMismatch { .. })
    ));

    let mut revoked_worker = worker.clone();
    revoked_worker.status = WorkerStatus::Revoked;
    assert!(matches!(
        validate_assignment_result(&ResultValidationContext {
            worker: &revoked_worker,
            ..ok_ctx
        }),
        Err(EvidenceRejection::WorkerRevoked(_))
    ));

    let mut other_tenant = worker.clone();
    other_tenant.tenant_id = "tenant-b".into();
    assert!(matches!(
        validate_assignment_result(&ResultValidationContext {
            worker: &other_tenant,
            ..ok_ctx
        }),
        Err(EvidenceRejection::TenantMismatch { .. })
    ));
}

#[test]
fn incompatible_environments_are_never_compared() {
    let env_a = EnvironmentId(sha256(b"env-a"));
    let env_b = EnvironmentId(sha256(b"env-b"));
    assert!(verify_comparable_environments(&env_a, &env_a, "orders").is_ok());
    let gap = verify_comparable_environments(&env_a, &env_b, "orders")
        .expect_err("must refuse incompatible environments");
    assert_eq!(gap.code, "ENVIRONMENT_INCOMPATIBLE");
}

#[test]
fn control_plane_secrets_cannot_be_dispatched_to_workers() {
    let (head, _) = sample_oids();
    let mut payload = AssignmentPayload {
        profile_name: "orders-check".into(),
        image:
            "alpine:3.20@sha256:0000000000000000000000000000000000000000000000000000000000000001"
                .into(),
        argv: vec!["/usr/local/bin/check".into()],
        label: "orders-check".into(),
        side: SourceSide::Head,
        commit_oid: head,
        scenario_id: "orders-check".into(),
        environment_id: EnvironmentId(sha256(b"env-1")),
        input_digest: sha256(b"in-1"),
        platform: "linux/amd64".into(),
        recipe_name: None,
        seed: None,
        env: vec![("SYCH_OBSERVATION_SIDE".into(), "head".into())],
        resources: AssignmentResources {
            memory_mb: 1024,
            cpu_millis: 1000,
            pids: 256,
            timeout_seconds: 60,
        },
        spec: None,
        typed_checks: None,
    };
    assert_no_control_plane_secrets(&payload, Redactor::builtin()).expect("clean payload");

    payload
        .env
        .push(("GITHUB_TOKEN".into(), "ghs_secret1234567890".into()));
    assert!(matches!(
        assert_no_control_plane_secrets(&payload, Redactor::builtin()),
        Err(EvidenceRejection::SecretLeakDetected(_))
    ));
}
