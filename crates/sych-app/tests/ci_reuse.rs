//! End-to-end tests for `#288` CI evidence reuse (`#219` local re-reviews + strict matching):
//! 1. Local re-review reuses matched CI evidence when revision, environment, and workflow config
//!    match, preserves clickable `job_url` links, and records `CI_REUSED_FROM`.
//! 2. `--fresh` reuses nothing; head commit drift, CI workflow config edits/deletion, and
//!    environment/command expectation drift reject prior CI evidence as explicit `UNKNOWN` (`CI_*`)
//!    gaps rather than silently reusing stale results.
//! 3. Deterministic 12-case verification matrix proving 0 false reuses and 0 false rejections
//!    (in `ci_reuse/matrix.rs`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;
use sych_adapters::ci::normalize::{AGGREGATE_CI_CONFIG_KEY, snapshot_ci_config_hashes};
use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_app::args::{Comparison, ModelSelection, Switch};
use sych_app::render::{self, Report};
use sych_app::review::{self, Parent, Request, Reviewed};
use sych_app::storage;
use sych_core::config::ServerConfig;
use sych_core::{Coverage, ReportView, RunFacts, RunId};
use sych_storage::{Storage, TENANT_LOCAL};
use tempfile::TempDir;

mod harness;
#[path = "ci_reuse/matrix.rs"]
mod matrix;

use harness::git;

const WORKFLOW_V1: &str = "name: CI\non: [pull_request]\njobs:\n  test:\n    runs-on: ubuntu-24.04\n    steps:\n      - run: cargo test --locked\n";
const WORKFLOW_V2: &str = "name: CI\non: [pull_request]\njobs:\n  test:\n    runs-on: ubuntu-24.04\n    steps:\n      - run: cargo test --all-features --locked\n";
const JUNIT_PASS: &str =
    r#"<testsuites><testsuite name="core"><testcase name="ok"/></testsuite></testsuites>"#;
const JOB_URL: &str = "https://github.com/acme/shop/actions/runs/42/job/4201";

fn git_rev_parse(dir: &Path, rev: &str) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["rev-parse", rev])
        .output()
        .expect("git rev-parse");
    assert!(out.status.success());
    String::from_utf8(out.stdout)
        .expect("utf8")
        .trim()
        .to_owned()
}

fn write_file(root: &Path, rel: &str, body: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }

    fs::write(full, body).expect("write");
}

pub(crate) fn init_repo(dir: &Path) -> (String, String) {
    git(dir, &["init", "-q", "-b", "main"]);
    write_file(dir, ".github/workflows/ci.yml", WORKFLOW_V1);
    write_file(dir, "src/lib.rs", "pub fn alpha() -> i32 { 1 }\n");
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "base"]);
    let base = git_rev_parse(dir, "HEAD");

    git(dir, &["checkout", "-qb", "feat"]);
    write_file(dir, "src/lib.rs", "pub fn alpha() -> i32 { 2 }\n");
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "feat change"]);
    let head = git_rev_parse(dir, "HEAD");
    (base, head)
}

fn manifest_json(head: &str, target_tip: &str, config_sha256: &str, toolchain: &str) -> String {
    json!({
        "schema_version": 1,
        "job": "github:acme/shop/actions/runs/42/jobs/4201",
        "tested_oid": head,
        "target_tip_oid": target_tip,
        "toolchain": toolchain,
        "target": "x86_64-unknown-linux-gnu",
        "features": ["default"],
        "command": "cargo test --locked",
        "config_sha256": config_sha256,
        "environment": "ubuntu-24.04",
        "job_url": JOB_URL
    })
    .to_string()
}

fn run_local(
    repo: &Path,
    cfg_path: &Path,
    base: &str,
    head: &str,
    parent: Parent,
    ci_facts: Vec<PathBuf>,
    ci_manifest: Option<PathBuf>,
) -> Report {
    let mut req = Request::new(
        Comparison {
            repo: repo.to_path_buf(),
            base: base.to_owned(),
            head: head.to_owned(),
            diff_base: None,
            fork: false,
        },
        Some(ModelSelection::Fake),
    );
    req.config = Some(cfg_path.to_path_buf());
    req.semantic = Switch::Off;
    req.parent = parent;
    req.ci_facts = ci_facts;
    req.ci_manifest = ci_manifest;
    match review::run_local_cli(req, None).expect("review run") {
        Reviewed::Report(report) => *report,
        Reviewed::Estimate(_) => panic!("unexpected estimate"),
    }
}

fn assert_drift_runs(repo: &Path, cfg_path: &Path, base: &str, head: &str, run1_id: RunId) {
    // 3. `--fresh` (Parent::None) must NOT reuse Run 1's CI evidence.
    let run3 = run_local(repo, cfg_path, base, head, Parent::None, vec![], None);
    assert!(run3.ci_facts.is_empty(), "--fresh must not reuse CI facts");

    // 4. Edit `.github/workflows/ci.yml` on branch -> explicit `--parent run1`: rejected as UNKNOWN.
    write_file(repo, ".github/workflows/ci.yml", WORKFLOW_V2);
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "change ci workflow"]);
    let head_v2 = git_rev_parse(repo, "HEAD");

    let run4 = run_local(
        repo,
        cfg_path,
        base,
        &head_v2,
        Parent::Run(run1_id),
        vec![],
        None,
    );
    assert!(
        run4.ci_facts.is_empty(),
        "stale/config-drifted CI not reused"
    );
    assert_eq!(run4.review_result.coverage, Coverage::Partial);
    assert!(
        run4.review_result
            .unresolved_questions
            .iter()
            .any(|q| q.starts_with("CI_STALE_RESULT for report `junit.xml`") && q.contains(JOB_URL)),
        "expected CI_STALE_RESULT with job link: {:?}",
        run4.review_result.unresolved_questions
    );

    // 5. Same head, new target-tip `.sych/config.yaml` expecting a different toolchain -> rejected.
    git(repo, &["checkout", "-q", "main"]);
    write_file(
        repo,
        ".sych/config.yaml",
        "schema_version: 1\nci:\n  expected_checks:\n    - name: junit.xml\n      toolchain: \"rustc 1.95.0\"\n",
    );
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "require rustc 1.95.0"]);
    let base_v2 = git_rev_parse(repo, "HEAD");

    let run5 = run_local(
        repo,
        cfg_path,
        &base_v2,
        head,
        Parent::Run(run1_id),
        vec![],
        None,
    );
    assert!(
        run5.ci_facts.is_empty(),
        "env/target-tip mismatched CI not reused"
    );
    assert_eq!(run5.review_result.coverage, Coverage::Partial);
    assert!(
        run5.review_result
            .unresolved_questions
            .iter()
            .any(|q| q.contains("CI_ENV_MISMATCH") || q.contains("CI_STALE_MERGE_RESULT")),
        "expected env/target mismatch gap: {:?}",
        run5.review_result.unresolved_questions
    );
}

#[test]
fn local_re_review_reuses_matching_ci_evidence_and_rejects_revision_config_and_env_drift() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).expect("mkdir repo");
    let cfg_dir = tmp.path().join("cfg");
    fs::create_dir_all(&cfg_dir).expect("mkdir cfg");
    let cfg_path = cfg_dir.join("sych.yaml");
    fs::write(&cfg_path, "schema_version: 1\nmode: personal\n").expect("write sych.yaml");
    let (base, head) = init_repo(&repo);

    let snap = LocalSnapshot::capture(&SnapshotRequest {
        repo: &repo,
        base: &base,
        head: &head,
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snapshot");
    let hashes = snapshot_ci_config_hashes(&snap, &[]);
    let agg_hash = hashes
        .get(AGGREGATE_CI_CONFIG_KEY)
        .expect("aggregate config hash")
        .to_string();

    let junit_path = tmp.path().join("junit.xml");
    let manifest_path = tmp.path().join("sych-ci.json");
    fs::write(&junit_path, JUNIT_PASS).expect("junit");
    fs::write(
        &manifest_path,
        manifest_json(&head, &base, &agg_hash, "rustc 1.94.1"),
    )
    .expect("manifest");

    // 1. Run 1 imports local CI facts + manifest.
    let run1 = run_local(
        &repo,
        &cfg_path,
        &base,
        &head,
        Parent::Latest,
        vec![junit_path],
        Some(manifest_path),
    );
    assert_eq!(run1.ci_facts.len(), 1);
    assert!(run1.ci_facts[0].bound_to(run1.snapshot.as_ref().expect("snapshot")));
    let view1 = ReportView::from_result(&run1.review_result, run1.snapshot.as_ref());
    let md1 = render::markdown(&run1, &view1);
    assert!(
        md1.contains("## CI evidence") && md1.contains(JOB_URL),
        "{md1}"
    );

    // 2. Run 2 re-reviews identical snapshot without --ci-facts -> reuses Run 1's CI evidence.
    let run2 = run_local(&repo, &cfg_path, &base, &head, Parent::Latest, vec![], None);
    assert_eq!(run2.ci_facts.len(), 1, "expected reused CI facts");
    assert!(
        run2.ci_facts[0]
            .limitations
            .iter()
            .any(|l| l.starts_with(&format!("CI_REUSED_FROM {}", run1.review_result.run_id))),
        "missing CI_REUSED_FROM marker: {:?}",
        run2.ci_facts[0].limitations
    );
    assert!(
        !run2
            .review_result
            .unresolved_questions
            .iter()
            .any(|q| q.starts_with("CI_")),
        "unexpected CI gap on exact match: {:?}",
        run2.review_result.unresolved_questions
    );
    let view2 = ReportView::from_result(&run2.review_result, run2.snapshot.as_ref());
    let md2 = render::markdown(&run2, &view2);
    assert!(
        md2.contains("## CI evidence") && md2.contains(JOB_URL),
        "{md2}"
    );

    // Stored facts artifact of Run 2 preserves reused CI facts for `sych show`.
    let server = ServerConfig::engine_default();
    let store_cfg = storage::store_config(Some(&cfg_path), &server).expect("store config");
    let stored_facts: RunFacts = storage::block_on(async {
        let st = Storage::open_local(&store_cfg).await.expect("open store");
        st.load_artifact(TENANT_LOCAL, run2.review_result.run_id, "facts")
            .await
            .expect("load facts")
    })
    .expect("block_on");
    assert_eq!(stored_facts.ci.len(), 1);

    assert_drift_runs(&repo, &cfg_path, &base, &head, run1.review_result.run_id);
}
