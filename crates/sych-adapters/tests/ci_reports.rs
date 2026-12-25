//! The CI report corpus: every supported format normalizes onto a real snapshot
//! with its bounds; malformed, XXE and over-deep reports are refused, not half-read.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sych_adapters::ci::normalize::{
    CommitBinding, NormalizeContext, normalize_github_check_runs, normalize_gitlab_jobs,
    snapshot_ci_config_hashes, verify_commit_binding,
};
use sych_adapters::ci::{CiError, import_as};
use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::github::CommitCheckRun;
use sych_adapters::gitlab::{GitlabJob, GitlabPipeline};
use sych_core::{
    CiArtifactStatus, CiBindingKind, CiCheckOutcome, CiConfigExpectation, CiFormat, CiManifest,
    CiMatchStatus, CiMismatchReason, TestStatus, Timestamp,
};

fn corpus(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/ci")
        .join(name);
    fs::read_to_string(path).expect("fixture")
}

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
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .expect("utf8")
        .trim()
        .to_owned()
}

/// A head that changes `src/lib.rs` and the test `tests/lib_test.rs`.
fn snapshot(dir: &Path) -> LocalSnapshot {
    git(dir, &["init", "-q", "-b", "main"]);
    fs::create_dir_all(dir.join("src")).expect("dir");
    fs::create_dir_all(dir.join("tests")).expect("dir");
    fs::write(dir.join("src/lib.rs"), "pub fn a() {}\n").expect("write");
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "base"]);
    fs::write(
        dir.join("src/lib.rs"),
        "pub fn a() {}\npub fn b() {}\npub fn c() {}\n",
    )
    .expect("write");
    fs::write(dir.join("tests/lib_test.rs"), "#[test] fn saves() {}\n").expect("write");
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "head"]);
    LocalSnapshot::capture(&SnapshotRequest {
        repo: dir,
        base: "HEAD~1",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snapshot")
}

#[test]
fn every_format_normalizes_with_its_limits() {
    let dir = tempfile::tempdir().expect("tempdir");
    let snap = snapshot(dir.path());
    let import = |name: &str, format| {
        import_as(&snap, name, &corpus(name), None, Some(format), None).expect(name)
    };

    let sarif = import("sarif.json", CiFormat::Sarif);
    assert_eq!(
        sarif.diagnostics.len(),
        1,
        "the dependency location is dropped"
    );
    assert_eq!(
        sarif.diagnostics[0].code.as_deref(),
        Some("clippy::unwrap_used")
    );
    assert!(
        sarif
            .limitations
            .iter()
            .any(|l| l.contains("tool clippy 0.1.94"))
    );
    assert!(
        sarif
            .limitations
            .iter()
            .any(|l| l.contains("outside the repository"))
    );

    let cq = import("code-quality.json", CiFormat::GitlabCodeQuality);
    assert_eq!(cq.diagnostics.len(), 1, "a traversing path is dropped");
    assert_eq!(cq.diagnostics[0].level, "error");

    for (name, format) in [
        ("lcov.info", CiFormat::Lcov),
        ("cobertura.xml", CiFormat::Cobertura),
    ] {
        let cov = import(name, format);
        assert_eq!(cov.coverage.len(), 1, "{name}");
        assert_eq!(cov.coverage[0].path, "src/lib.rs");
        assert!(cov.coverage[0].hit.contains(&1) && !cov.coverage[0].hit.contains(&2));
    }

    let outcomes = import("outcomes.json", CiFormat::SychManifest);
    assert_eq!(
        outcomes.tests[0].status,
        TestStatus::Failed,
        "exit 101 is a failure"
    );
    let assertions: Vec<_> = outcomes
        .tests
        .iter()
        .filter(|t| t.suite == "assertion")
        .map(|t| t.status)
        .collect();
    assert_eq!(
        assertions,
        [TestStatus::Passed, TestStatus::Failed, TestStatus::Skipped],
        "an event order is compared whole; nothing recorded is not a pass"
    );
    assert!(
        outcomes
            .limitations
            .iter()
            .any(|l| l.starts_with("TEST_CHANGED: tests/lib_test.rs")),
        "{:?}",
        outcomes.limitations
    );
}

#[test]
fn malformed_xxe_and_deep_reports_are_refused_or_inert() {
    let dir = tempfile::tempdir().expect("tempdir");
    let snap = snapshot(dir.path());
    let refused = import_as(
        &snap,
        "bad.sarif",
        &corpus("malformed.sarif.json"),
        None,
        Some(CiFormat::Sarif),
        None,
    );
    assert!(
        matches!(refused, Err(CiError::Malformed { .. })),
        "{refused:?}"
    );

    // quick-xml never resolves external entities: the reference fails instead of reading a file.
    let xxe = import_as(
        &snap,
        "x.xml",
        &corpus("junit-xxe.xml"),
        None,
        Some(CiFormat::Junit),
        None,
    );
    if let Ok(facts) = &xxe {
        assert!(
            facts.tests.iter().all(|t| !t.name.contains("root:")),
            "{facts:?}"
        );
    }

    let deep = format!(
        "<testsuites>{}{}</testsuites>",
        "<a>".repeat(200),
        "</a>".repeat(200)
    );
    let deep = import_as(&snap, "deep.xml", &deep, None, Some(CiFormat::Junit), None);
    assert!(matches!(deep, Err(CiError::Malformed { .. })), "{deep:?}");
    let bad_lcov = import_as(&snap, "l", "DA:1,1\n", None, Some(CiFormat::Lcov), None);
    assert!(matches!(bad_lcov, Err(CiError::Malformed { .. })));
}

#[test]
fn github_check_runs_fixture_normalizes_retries_skipped_infra_stale_and_config_drift() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join(".github/workflows")).expect("wf dir");
    fs::write(
        dir.path().join(".github/workflows/ci.yml"),
        "name: CI\non: [pull_request]\n",
    )
    .expect("wf");
    let snap = snapshot(dir.path());
    let head_hex = snap.snapshot.head.hex().to_owned();

    let raw_text = corpus("github-check-runs.json")
        .replace("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", &head_hex);
    let parsed: serde_json::Value = serde_json::from_str(&raw_text).expect("json");
    let runs: Vec<CommitCheckRun> =
        serde_json::from_value(parsed["check_runs"].clone()).expect("check runs");

    let config_hashes = snapshot_ci_config_hashes(&snap, &[]);
    let normalized = normalize_github_check_runs(
        &NormalizeContext {
            provider_instance: "github.com",
            repository: "acme/shop",
            snapshot: &snap.snapshot,
            mirror: Some(dir.path()),
            config_hashes: &config_hashes,
            expectations: &[],
        },
        &runs,
    );

    assert_github_check_outcomes(&normalized);

    // Re-evaluating with a mismatched config expectation rejects `cargo-test` as CI_CONFIG_MISMATCH.
    let mismatch_exp = CiConfigExpectation {
        name: "cargo-test".into(),
        config_sha256: Some(
            "sha256:ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"
                .parse()
                .expect("digest"),
        ),
        ..CiConfigExpectation::default()
    };
    let with_exp = normalize_github_check_runs(
        &NormalizeContext {
            provider_instance: "github.com",
            repository: "acme/shop",
            snapshot: &snap.snapshot,
            mirror: Some(dir.path()),
            config_hashes: &config_hashes,
            expectations: &[mismatch_exp],
        },
        &runs,
    );
    let mismatched = with_exp
        .iter()
        .find(|c| c.name == "cargo-test")
        .expect("cargo-test");
    assert_eq!(
        mismatched.match_status,
        CiMatchStatus::Unmatched {
            reasons: vec![CiMismatchReason::CommandConfigMismatch]
        }
    );
    assert_eq!(mismatched.to_gap().expect("gap").code, "CI_CONFIG_MISMATCH");
}

fn assert_github_check_outcomes(normalized: &[sych_core::CiCheckRun]) {
    // 6 raw check runs collapse into 5 logical checks because `cargo-test` was retried once.
    assert_eq!(normalized.len(), 5, "{normalized:#?}");

    let cargo_test = normalized
        .iter()
        .find(|c| c.name == "cargo-test")
        .expect("cargo-test");
    assert_eq!(cargo_test.external_id, "1002");
    assert_eq!(cargo_test.retried_count, 1);
    assert_eq!(cargo_test.outcome, CiCheckOutcome::Passed);
    assert!(cargo_test.is_matched());
    assert_eq!(
        cargo_test.safe_job_url().as_deref(),
        Some("https://github.com/acme/shop/actions/runs/50/job/1002")
    );
    assert!(cargo_test.to_gap().is_none());

    let lint = normalized.iter().find(|c| c.name == "lint").expect("lint");
    assert_eq!(lint.outcome, CiCheckOutcome::Skipped);
    assert!(!lint.is_matched());
    let lint_gap = lint.to_gap().expect("lint gap");
    assert_eq!(lint_gap.code, "CI_JOB_SKIPPED");
    assert!(
        lint_gap
            .detail
            .contains("https://github.com/acme/shop/actions/runs/50/job/1003")
    );

    let integration = normalized
        .iter()
        .find(|c| c.name == "integration")
        .expect("integration");
    assert_eq!(integration.outcome, CiCheckOutcome::InfrastructureFailure);
    let infra_gap = integration.to_gap().expect("infra gap");
    assert_eq!(infra_gap.code, "CI_INFRA_FAILURE");
    assert!(
        infra_gap
            .detail
            .contains("https://github.com/acme/shop/actions/runs/50/job/1004")
    );

    let stale = normalized
        .iter()
        .find(|c| c.name == "stale-check")
        .expect("stale-check");
    assert!(!stale.is_matched());
    assert_eq!(stale.to_gap().expect("stale gap").code, "CI_STALE_RESULT");

    let neutral = normalized
        .iter()
        .find(|c| c.name == "advisory-neutral")
        .expect("advisory-neutral");
    assert_eq!(neutral.outcome, CiCheckOutcome::Skipped);
    assert_eq!(
        neutral.to_gap().expect("neutral gap").code,
        "CI_JOB_SKIPPED"
    );
}

fn setup_merged_result_repo(dir: &Path) -> (String, String, String) {
    git(dir, &["init", "-q", "-b", "main"]);
    fs::create_dir_all(dir.join("src")).expect("dir");
    fs::write(dir.join(".gitlab-ci.yml"), "stages: [test]\n").expect("ci");
    fs::write(dir.join("src/lib.rs"), "pub fn a() {}\n").expect("write");
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "base"]);
    let base_sha = git(dir, &["rev-parse", "HEAD"]);

    git(dir, &["checkout", "-q", "-b", "feat"]);
    fs::write(dir.join("src/lib.rs"), "pub fn a() {}\npub fn b() {}\n").expect("write");
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "head"]);
    let head_sha = git(dir, &["rev-parse", "HEAD"]);

    // Synthetic merged-results commit: parent 1 = base_sha, parent 2 = head_sha.
    git(dir, &["checkout", "-q", "-B", "mr-merge", &base_sha]);
    git(
        dir,
        &["merge", "-q", "--no-ff", "-m", "merge result", &head_sha],
    );
    let merge_sha = git(dir, &["rev-parse", "HEAD"]);
    (base_sha, head_sha, merge_sha)
}

#[test]
fn gitlab_jobs_fixture_normalizes_synthetic_merge_retries_infra_allow_failure_and_expiry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (base_sha, head_sha, merge_sha) = setup_merged_result_repo(dir.path());

    let snap = LocalSnapshot::capture(&SnapshotRequest {
        repo: dir.path(),
        base: &base_sha,
        head: &head_sha,
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snapshot");

    assert_eq!(
        verify_commit_binding(
            Some(dir.path()),
            Some(&merge_sha),
            &head_sha,
            &base_sha,
            true
        ),
        CommitBinding::MergeResult {
            target_parent: base_sha.clone()
        }
    );

    let raw_text = corpus("gitlab-jobs.json")
        .replace("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", &merge_sha)
        .replace("refs/merge-requests/7/head", "refs/merge-requests/7/merge");
    let parsed: serde_json::Value = serde_json::from_str(&raw_text).expect("json");
    let pipelines: Vec<GitlabPipeline> =
        serde_json::from_value(parsed["pipelines"].clone()).expect("pipelines");
    let jobs: Vec<GitlabJob> = serde_json::from_value(parsed["jobs"].clone()).expect("jobs");

    let config_hashes = snapshot_ci_config_hashes(&snap, &[]);
    let now = Timestamp::from_second(1_767_225_600).expect("2026-01-01");
    let normalized = normalize_gitlab_jobs(
        &NormalizeContext {
            provider_instance: "gitlab.example",
            repository: "acme/shop",
            snapshot: &snap.snapshot,
            mirror: Some(dir.path()),
            config_hashes: &config_hashes,
            expectations: &[],
        },
        &pipelines,
        &jobs,
        now,
    );

    assert_gitlab_normalized_jobs(&normalized, &base_sha);

    // Advance main so target_tip drifts away from the synthetic merge commit's parent 1.
    git(dir.path(), &["checkout", "-q", "main"]);
    fs::write(dir.path().join("README.md"), "target advanced\n").expect("readme");
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-q", "-m", "advance main"]);
    let new_base = git(dir.path(), &["rev-parse", "HEAD"]);
    assert_eq!(
        verify_commit_binding(
            Some(dir.path()),
            Some(&merge_sha),
            &head_sha,
            &new_base,
            true
        ),
        CommitBinding::StaleMergeResult {
            target_parent: base_sha
        }
    );

    let drifted_snap = LocalSnapshot::capture(&SnapshotRequest {
        repo: dir.path(),
        base: &new_base,
        head: &head_sha,
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("drifted snapshot");
    let empty = BTreeMap::new();
    let drifted = normalize_gitlab_jobs(
        &NormalizeContext {
            provider_instance: "gitlab.example",
            repository: "acme/shop",
            snapshot: &drifted_snap.snapshot,
            mirror: Some(dir.path()),
            config_hashes: &empty,
            expectations: &[],
        },
        &pipelines,
        &jobs,
        now,
    );
    let drifted_unit = drifted.iter().find(|c| c.name == "unit").expect("unit");
    assert!(!drifted_unit.is_matched());
    assert_eq!(
        drifted_unit.to_gap().expect("stale merge gap").code,
        "CI_STALE_MERGE_RESULT"
    );
}

fn assert_gitlab_normalized_jobs(normalized: &[sych_core::CiCheckRun], base_sha: &str) {
    assert_eq!(normalized.len(), 5, "{normalized:#?}");

    let unit = normalized.iter().find(|c| c.name == "unit").expect("unit");
    assert_eq!(unit.external_id, "7002");
    assert_eq!(unit.retried_count, 1);
    assert_eq!(unit.revision.binding, CiBindingKind::MergeResult);
    assert!(unit.revision.synthetic_merge);
    assert_eq!(unit.revision.target_tip_sha.as_deref(), Some(base_sha));
    assert!(matches!(
        unit.artifact_status,
        CiArtifactStatus::Present { .. }
    ));
    assert!(unit.is_matched());
    assert_eq!(
        unit.safe_job_url().as_deref(),
        Some("https://gitlab.example/acme/shop/-/jobs/7002")
    );

    let infra = normalized
        .iter()
        .find(|c| c.name == "infra-flaky")
        .expect("infra-flaky");
    assert_eq!(infra.outcome, CiCheckOutcome::InfrastructureFailure);
    assert_eq!(
        infra.failure_reason.as_deref(),
        Some("runner_system_failure")
    );
    assert_eq!(infra.to_gap().expect("gap").code, "CI_INFRA_FAILURE");

    let soft_lint = normalized
        .iter()
        .find(|c| c.name == "soft-lint")
        .expect("soft-lint");
    assert_eq!(soft_lint.outcome, CiCheckOutcome::Failed);
    assert_eq!(soft_lint.allow_failure, Some(true));
    assert!(!soft_lint.is_matched());
    assert_eq!(
        soft_lint.to_gap().expect("gap").code,
        "CI_ALLOW_FAILURE_UNVERIFIED"
    );

    let manual = normalized
        .iter()
        .find(|c| c.name == "e2e-manual")
        .expect("e2e-manual");
    assert_eq!(manual.outcome, CiCheckOutcome::Skipped);
    assert_eq!(manual.to_gap().expect("gap").code, "CI_JOB_SKIPPED");

    let expired = normalized
        .iter()
        .find(|c| c.name == "expired-report")
        .expect("expired-report");
    assert!(matches!(
        expired.artifact_status,
        CiArtifactStatus::Expired { .. }
    ));
    assert_eq!(expired.to_gap().expect("gap").code, "CI_ARTIFACT_EXPIRED");
}

#[test]
fn manifest_with_config_and_target_tip_binds_strictly_and_preserves_job_url() {
    let dir = tempfile::tempdir().expect("tempdir");
    let snap = snapshot(dir.path());
    let head = snap.snapshot.head.hex().to_owned();
    let target = snap.snapshot.target_tip.hex().to_owned();

    let raw = corpus("ci-manifest-with-config.json")
        .replace("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", &head);
    let mut manifest: CiManifest = serde_json::from_str(&raw).expect("manifest");
    manifest.target_tip_oid = Some(target);
    let junit = r#"<testsuites><testsuite name="s"><testcase name="ok"/></testsuite></testsuites>"#;

    let matched = import_as(
        &snap,
        "junit.xml",
        junit,
        Some(&manifest),
        Some(CiFormat::Junit),
        None,
    )
    .expect("import");
    assert!(matched.bound_to(&snap.snapshot));
    assert_eq!(
        matched.job_url().as_deref(),
        Some("https://github.com/acme/shop/actions/runs/50/job/1002")
    );
    let ev = matched
        .to_evidence(&snap.snapshot, Timestamp::now())
        .expect("ev");
    assert!(ev.producer.config_hash.is_some());
    assert!(
        ev.limitations
            .iter()
            .any(|l| l.contains("https://github.com/acme/shop/actions/runs/50/job/1002"))
    );

    // Mismatched target_tip_oid invalidates binding -> STALE.
    manifest.target_tip_oid = Some("1".repeat(40));
    let stale = import_as(
        &snap,
        "junit.xml",
        junit,
        Some(&manifest),
        Some(CiFormat::Junit),
        None,
    )
    .expect("import stale");
    assert!(!stale.bound_to(&snap.snapshot));
    assert!(stale.limitations.iter().any(|l| l.starts_with("STALE")));
}
