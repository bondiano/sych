//! Deterministic 12-case verification matrix for `#288` CI evidence matching & reuse.

use std::collections::BTreeMap;
use std::fs;
use std::slice;
use std::time::Instant;

use sych_adapters::ci::normalize::{combined_config_hash, snapshot_ci_config_hashes};
use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_core::{
    CiArtifactStatus, CiBindingKind, CiCheckOutcome, CiCheckRun, CiCommandConfigIdentity,
    CiConfigExpectation, CiEnvironmentIdentity, CiMatchStatus, CiProvider, CiReuseInput,
    CiRevisionIdentity, RunId, SchemaVersion, Sha256Digest, SourceSnapshot, evaluate_check_run,
    reuse_parent_ci, sha256,
};
use tempfile::TempDir;

use super::init_repo;

struct CheckSpec<'a> {
    binding: CiBindingKind,
    source_head: &'a str,
    target_tip: Option<&'a str>,
    outcome: CiCheckOutcome,
    allow_failure: Option<bool>,
    toolchain: &'a str,
    target: &'a str,
    command: &'a str,
    cfg_hash: Option<Sha256Digest>,
}

fn build_check(snap: &SourceSnapshot, spec: CheckSpec<'_>) -> CiCheckRun {
    let revision = CiRevisionIdentity {
        execution_sha: spec.source_head.to_owned(),
        source_head_sha: spec.source_head.to_owned(),
        target_tip_sha: spec.target_tip.map(str::to_owned),
        tested_sha: Some(spec.source_head.to_owned()),
        binding: spec.binding,
        synthetic_merge: spec.binding == CiBindingKind::MergeResult,
    };
    let environment = CiEnvironmentIdentity {
        provider: CiProvider::Github,
        provider_instance: "github.com".into(),
        repository: "acme/shop".into(),
        runner: Some("ubuntu-24.04".into()),
        toolchain: Some(spec.toolchain.into()),
        target: Some(spec.target.into()),
        environment: Some("ci".into()),
    };
    let command_config = CiCommandConfigIdentity {
        workflow: Some(".github/workflows/ci.yml".into()),
        job_name: "unit".into(),
        stage: Some("test".into()),
        event: Some("pull_request".into()),
        command: Some(spec.command.into()),
        features: vec!["default".into()],
        config_sha256: spec.cfg_hash,
    };
    let mut check = CiCheckRun {
        schema_version: SchemaVersion,
        source_snapshot_id: snap.id.clone(),
        provider: CiProvider::Github,
        provider_instance: "github.com".into(),
        repository: "acme/shop".into(),
        external_id: "100".into(),
        pipeline_or_run_id: Some("10".into()),
        attempt: 1,
        retried_count: 0,
        name: "unit".into(),
        status: "completed".into(),
        raw_conclusion: Some("success".into()),
        failure_reason: None,
        outcome: spec.outcome,
        allow_failure: spec.allow_failure,
        job_url: Some("https://github.com/acme/shop/actions/runs/10/job/100".into()),
        revision,
        environment,
        command_config,
        identity_sha256: sha256(b""),
        artifact_status: CiArtifactStatus::NotExpected,
        started_at: None,
        completed_at: None,
        reused_from: None,
        match_status: CiMatchStatus::Matched,
        limitations: Vec::new(),
    };
    check.refresh_identity();
    check
}

struct MatrixCase<'a> {
    label: &'a str,
    prior: CiCheckRun,
    hashes: &'a BTreeMap<String, Sha256Digest>,
    expectation: Option<&'a CiConfigExpectation>,
    expect_reuse: bool,
    expect_code: Option<&'a str>,
}

fn default_spec(head: &str, wf_hash: Sha256Digest) -> CheckSpec<'_> {
    CheckSpec {
        binding: CiBindingKind::SourceHead,
        source_head: head,
        target_tip: None,
        outcome: CiCheckOutcome::Passed,
        allow_failure: None,
        toolchain: "rustc 1.94",
        target: "x86_64-unknown-linux-gnu",
        command: "cargo test --locked",
        cfg_hash: Some(wf_hash),
    }
}

struct MatrixEnv<'a> {
    snap: &'a SourceSnapshot,
    base: &'a str,
    head: &'a str,
    other_sha: &'a str,
    wf_hash: &'a Sha256Digest,
    hashes: &'a BTreeMap<String, Sha256Digest>,
    empty_hashes: &'a BTreeMap<String, Sha256Digest>,
    base_exp: &'a CiConfigExpectation,
}

fn case_entry<'a>(
    label: &'a str,
    prior: CiCheckRun,
    hashes: &'a BTreeMap<String, Sha256Digest>,
    expectation: Option<&'a CiConfigExpectation>,
    expect_code: Option<&'a str>,
) -> MatrixCase<'a> {
    MatrixCase {
        label,
        prior,
        hashes,
        expectation,
        expect_reuse: expect_code.is_none(),
        expect_code,
    }
}

fn matrix_cases<'a>(env: &MatrixEnv<'a>) -> Vec<MatrixCase<'a>> {
    let mk = |f: fn(&mut CheckSpec<'a>)| {
        let mut s = default_spec(env.head, env.wf_hash.clone());
        f(&mut s);
        build_check(env.snap, s)
    };
    let mut merge_ok = default_spec(env.head, env.wf_hash.clone());
    merge_ok.binding = CiBindingKind::MergeResult;
    merge_ok.target_tip = Some(env.base);
    let mut merge_drift = default_spec(env.head, env.wf_hash.clone());
    merge_drift.binding = CiBindingKind::MergeResult;
    merge_drift.target_tip = Some(env.other_sha);
    let stale_head = default_spec(env.other_sha, env.wf_hash.clone());
    let cfg_drift = default_spec(env.head, sha256(b"different-workflow"));
    let (h, exp) = (env.hashes, Some(env.base_exp));
    vec![
        case_entry("source_head_exact_match", mk(|_| {}), h, exp, None),
        case_entry(
            "merge_result_exact_match",
            build_check(env.snap, merge_ok),
            h,
            exp,
            None,
        ),
        case_entry(
            "stale_head_sha",
            build_check(env.snap, stale_head),
            h,
            exp,
            Some("CI_STALE_RESULT"),
        ),
        case_entry(
            "merge_result_target_tip_drift",
            build_check(env.snap, merge_drift),
            h,
            exp,
            Some("CI_STALE_MERGE_RESULT"),
        ),
        case_entry(
            "unverified_binding",
            mk(|s| s.binding = CiBindingKind::Unverified),
            h,
            exp,
            Some("CI_BINDING_UNVERIFIED"),
        ),
        case_entry(
            "env_toolchain_mismatch",
            mk(|s| s.toolchain = "rustc 1.80"),
            h,
            exp,
            Some("CI_ENV_MISMATCH"),
        ),
        case_entry(
            "env_target_mismatch",
            mk(|s| s.target = "aarch64-unknown-linux-gnu"),
            h,
            exp,
            Some("CI_ENV_MISMATCH"),
        ),
        case_entry(
            "command_mismatch",
            mk(|s| s.command = "cargo test --lib"),
            h,
            exp,
            Some("CI_CONFIG_MISMATCH"),
        ),
        case_entry(
            "workflow_config_hash_drift",
            build_check(env.snap, cfg_drift),
            h,
            exp,
            Some("CI_CONFIG_MISMATCH"),
        ),
        case_entry(
            "workflow_config_deleted",
            mk(|_| {}),
            env.empty_hashes,
            None,
            Some("CI_CONFIG_MISMATCH"),
        ),
        case_entry(
            "infra_failure_never_reused",
            mk(|s| s.outcome = CiCheckOutcome::InfrastructureFailure),
            h,
            exp,
            Some("CI_INFRA_FAILURE"),
        ),
        case_entry(
            "allow_failure_failed_never_reused",
            mk(|s| {
                s.outcome = CiCheckOutcome::Failed;
                s.allow_failure = Some(true);
            }),
            h,
            exp,
            Some("CI_ALLOW_FAILURE_UNVERIFIED"),
        ),
    ]
}

#[test]
fn deterministic_ci_reuse_verification_matrix() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).expect("mkdir repo");
    let (base, head) = init_repo(&repo);
    let snap = LocalSnapshot::capture(&SnapshotRequest {
        repo: &repo,
        base: &base,
        head: &head,
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snapshot");

    let config_hashes = snapshot_ci_config_hashes(&snap, &[]);
    let wf_hash = combined_config_hash(&config_hashes, Some(".github/workflows/ci.yml"), &[])
        .expect("workflow hash");
    let parent_run = RunId::new_v7();
    let base_exp = CiConfigExpectation {
        name: "unit".into(),
        workflow: Some(".github/workflows/ci.yml".into()),
        stage: Some("test".into()),
        toolchain: Some("rustc 1.94".into()),
        target: Some("x86_64-unknown-linux-gnu".into()),
        environment: Some("ci".into()),
        command: Some("cargo test --locked".into()),
        features: vec!["default".into()],
        config_sha256: Some(wf_hash.clone()),
        require_artifact: false,
    };
    let other_sha = "f".repeat(40);
    let empty_hashes: BTreeMap<String, Sha256Digest> = BTreeMap::new();
    let cases = matrix_cases(&MatrixEnv {
        snap: &snap.snapshot,
        base: &base,
        head: &head,
        other_sha: &other_sha,
        wf_hash: &wf_hash,
        hashes: &config_hashes,
        empty_hashes: &empty_hashes,
        base_exp: &base_exp,
    });

    let start = Instant::now();
    let (mut true_reuses, mut true_rejects) = (0usize, 0usize);
    for case in &cases {
        let exps: Vec<CiConfigExpectation> = case.expectation.iter().copied().cloned().collect();
        let outcome = reuse_parent_ci(&CiReuseInput {
            parent_run,
            prior_facts: &[],
            prior_checks: slice::from_ref(&case.prior),
            snapshot: &snap.snapshot,
            current_config_hashes: case.hashes,
            expectations: &exps,
            already_supplied_reports: &[],
            already_supplied_checks: &[],
        });
        let reused = !outcome.reused_checks.is_empty();
        assert_eq!(
            reused, case.expect_reuse,
            "case `{}`: {outcome:#?}",
            case.label
        );
        if reused {
            true_reuses += 1;
        } else {
            true_rejects += 1;
        }

        if let Some(code) = case.expect_code {
            assert!(
                outcome.unmatched_gaps.iter().any(|g| g.code == code),
                "case `{}`: expected `{code}`, got {outcome:#?}",
                case.label
            );
        }
    }
    let elapsed_us = start.elapsed().as_micros();
    assert_eq!((true_reuses, true_rejects), (2, 10));

    let mut idemp = cases[0].prior.clone();
    evaluate_check_run(&mut idemp, &snap.snapshot, Some(&base_exp));
    let first_id = idemp.identity_sha256.clone();
    evaluate_check_run(&mut idemp, &snap.snapshot, Some(&base_exp));
    assert_eq!(idemp.identity_sha256, first_id);
    assert!(idemp.is_matched());
    let _ = elapsed_us;
}
