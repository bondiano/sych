//! Unit tests for CI evidence strict matching and cross-run reuse.

use std::collections::BTreeMap;
use std::slice;

use super::check::{
    CiCommandConfigIdentity, CiEnvironmentIdentity, CiRevisionIdentity, compute_identity_sha256,
};
use super::{
    CiArtifactStatus, CiBindingKind, CiCheckOutcome, CiCheckRun, CiConfigExpectation,
    CiMatchStatus, CiProvider, CiReuseInput, evaluate_check_run, reuse_parent_ci,
};
use crate::{
    ComparisonMode, GitHashAlgorithm, GitObjectId, RunId, SchemaVersion, Sha256Digest,
    SnapshotHeadKind, SourceSnapshot, SourceSnapshotId, Timestamp, sha256,
};

fn oid(ch: char) -> GitObjectId {
    GitObjectId::new(GitHashAlgorithm::Sha1, &ch.to_string().repeat(40)).expect("oid")
}

fn snapshot(head: char, target: char) -> SourceSnapshot {
    SourceSnapshot {
        schema_version: SchemaVersion,
        id: SourceSnapshotId(sha256(format!("{head}:{target}").as_bytes())),
        repository: "local:test".into(),
        comparison: ComparisonMode::MergeBase,
        target_ref: Some("main".into()),
        head_ref: Some("feat".into()),
        target_tip: oid(target),
        diff_base: oid(target),
        head: oid(head),
        head_kind: SnapshotHeadKind::Committed,
        project: None,
        diff_manifest_hash: sha256(b"diff"),
        source_manifest_hash: sha256(b"source"),
        created_at: Timestamp::now(),
    }
}

fn sample_check(
    snap: &SourceSnapshot,
    binding: CiBindingKind,
    target_tip: Option<String>,
) -> CiCheckRun {
    let revision = CiRevisionIdentity {
        execution_sha: snap.head.hex().to_owned(),
        source_head_sha: snap.head.hex().to_owned(),
        target_tip_sha: target_tip,
        tested_sha: Some(snap.head.hex().to_owned()),
        binding,
        synthetic_merge: binding == CiBindingKind::MergeResult,
    };
    let environment = CiEnvironmentIdentity {
        provider: CiProvider::Github,
        provider_instance: "github.com".into(),
        repository: "acme/shop".into(),
        runner: Some("ubuntu-24.04".into()),
        toolchain: Some("rust-1.94".into()),
        target: Some("x86_64-unknown-linux-gnu".into()),
        environment: Some("ci".into()),
    };
    let command_config = CiCommandConfigIdentity {
        workflow: Some(".github/workflows/ci.yml".into()),
        job_name: "test".into(),
        stage: None,
        event: Some("pull_request".into()),
        command: Some("cargo test --all-features".into()),
        features: vec!["default".into()],
        config_sha256: Some(sha256(b"workflow-v1")),
    };
    let identity_sha256 = compute_identity_sha256(&revision, &environment, &command_config);
    CiCheckRun {
        schema_version: SchemaVersion,
        source_snapshot_id: snap.id.clone(),
        provider: CiProvider::Github,
        provider_instance: "github.com".into(),
        repository: "acme/shop".into(),
        external_id: "9001".into(),
        pipeline_or_run_id: Some("100".into()),
        attempt: 1,
        retried_count: 0,
        name: "test".into(),
        status: "completed".into(),
        raw_conclusion: Some("success".into()),
        failure_reason: None,
        outcome: CiCheckOutcome::Passed,
        allow_failure: None,
        job_url: Some("https://github.com/acme/shop/actions/runs/100/job/9001".into()),
        revision,
        environment,
        command_config,
        identity_sha256,
        artifact_status: CiArtifactStatus::NotExpected,
        started_at: None,
        completed_at: None,
        reused_from: None,
        match_status: CiMatchStatus::Matched,
        limitations: Vec::new(),
    }
}

#[test]
fn reuse_accepts_exact_match_and_rejects_revision_target_env_and_config_drift() {
    let snap_v1 = snapshot('a', 'b');
    let parent = RunId::new_v7();
    let check = sample_check(
        &snap_v1,
        CiBindingKind::MergeResult,
        Some(snap_v1.target_tip.hex().to_owned()),
    );
    let mut hashes = BTreeMap::from([(".github/workflows/ci.yml".into(), sha256(b"workflow-v1"))]);

    let run_reuse = |snap: &SourceSnapshot,
                     hashes: &BTreeMap<String, Sha256Digest>,
                     exps: &[CiConfigExpectation]| {
        reuse_parent_ci(&CiReuseInput {
            parent_run: parent,
            prior_facts: &[],
            prior_checks: slice::from_ref(&check),
            snapshot: snap,
            current_config_hashes: hashes,
            expectations: exps,
            already_supplied_reports: &[],
            already_supplied_checks: &[],
        })
    };

    // 1. Exact match -> reused with original job URL preserved.
    let ok = run_reuse(&snap_v1, &hashes, &[]);
    assert_eq!(ok.reused_checks.len(), 1);
    assert_eq!(ok.unmatched_gaps.len(), 0);
    assert_eq!(ok.reused_checks[0].reused_from, Some(parent));
    assert_eq!(
        ok.reused_checks[0].safe_job_url().as_deref(),
        Some("https://github.com/acme/shop/actions/runs/100/job/9001")
    );

    // 2. Target tip moved -> stale synthetic merge commit rejected as CI_STALE_MERGE_RESULT.
    let snap_target_moved = snapshot('a', 'c');
    let drifted = run_reuse(&snap_target_moved, &hashes, &[]);
    assert_eq!(drifted.reused_checks.len(), 0);
    assert_eq!(drifted.unmatched_gaps[0].code, "CI_STALE_MERGE_RESULT");

    // 3. Head commit changed -> stale revision rejected as CI_STALE_RESULT.
    let snap_new_head = snapshot('d', 'b');
    let stale = run_reuse(&snap_new_head, &hashes, &[]);
    assert_eq!(stale.reused_checks.len(), 0);
    assert_eq!(stale.unmatched_gaps[0].code, "CI_STALE_RESULT");

    // 4. Workflow file changed -> config mismatch rejected as CI_CONFIG_MISMATCH.
    hashes.insert(".github/workflows/ci.yml".into(), sha256(b"workflow-v2"));
    let config_drift = run_reuse(&snap_v1, &hashes, &[]);
    assert_eq!(config_drift.reused_checks.len(), 0);
    assert_eq!(config_drift.unmatched_gaps[0].code, "CI_CONFIG_MISMATCH");

    // 5. Toolchain expectation mismatch -> rejected as CI_ENV_MISMATCH.
    hashes.insert(".github/workflows/ci.yml".into(), sha256(b"workflow-v1"));
    let exp = CiConfigExpectation {
        name: "test".into(),
        toolchain: Some("rust-1.95".into()),
        ..CiConfigExpectation::default()
    };
    let env_drift = run_reuse(&snap_v1, &hashes, &[exp]);
    assert_eq!(env_drift.reused_checks.len(), 0);
    assert_eq!(env_drift.unmatched_gaps[0].code, "CI_ENV_MISMATCH");
}

#[test]
fn skipped_infra_failure_and_allow_failure_checks_are_unmatched_unknown() {
    let snap = snapshot('a', 'b');
    for (outcome, allow_failure, expected_code) in [
        (CiCheckOutcome::Skipped, None, "CI_JOB_SKIPPED"),
        (CiCheckOutcome::Cancelled, None, "CI_JOB_CANCELLED"),
        (
            CiCheckOutcome::InfrastructureFailure,
            None,
            "CI_INFRA_FAILURE",
        ),
        (CiCheckOutcome::Incomplete, None, "CI_JOB_INCOMPLETE"),
        (
            CiCheckOutcome::Failed,
            Some(true),
            "CI_ALLOW_FAILURE_UNVERIFIED",
        ),
    ] {
        let mut check = sample_check(&snap, CiBindingKind::SourceHead, None);
        check.outcome = outcome;
        check.allow_failure = allow_failure;
        evaluate_check_run(&mut check, &snap, None);
        assert!(!check.is_matched(), "{outcome:?}");
        let gap = check.to_gap().expect("gap");
        assert_eq!(gap.code, expected_code, "{outcome:?}");
        assert!(
            gap.detail
                .contains("https://github.com/acme/shop/actions/runs/100/job/9001")
        );
    }
}
