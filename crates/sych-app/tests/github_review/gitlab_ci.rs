//! End-to-end GitLab MR `--ci-checks` normalization test: merged-results synthetic merge commit
//! binding, retries, infrastructure failures, `allow_failure: true`, skipped/manual jobs, expired
//! artifacts, clickable job URLs, and `target_tip` drift (`CI_STALE_MERGE_RESULT`).

#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempfile::TempDir;

use super::fixture::{
    RepoFixture, create_repo_fixture, fixture_git_root, git_cmd, git_stdout, run_sych,
    write_personal_config,
};
use super::gitlab::{NO_GITLAB_ENV, install_fake_glab, merge_request};
use super::server::{CANARY_TOKEN, MockState, SharedState, spawn_mock_server};

fn gitlab_merged_result_jobs(merge_sha: &str) -> Vec<Value> {
    vec![
        json!({
            "id": 7001, "name": "unit", "stage": "test", "status": "failed",
            "allow_failure": false, "failure_reason": "runner_system_failure",
            "web_url": "https://gitlab.example/acme/shop/-/jobs/7001",
            "ref": "refs/merge-requests/7/merge",
            "pipeline": { "id": 700, "sha": merge_sha, "ref": "refs/merge-requests/7/merge", "source": "merge_request_event" }
        }),
        json!({
            "id": 7002, "name": "unit", "stage": "test", "status": "success",
            "allow_failure": false, "failure_reason": null,
            "web_url": "https://gitlab.example/acme/shop/-/jobs/7002",
            "ref": "refs/merge-requests/7/merge",
            "artifacts_file": { "filename": "artifacts.zip", "size": 1024 },
            "artifacts_expire_at": "2030-01-01T00:00:00Z",
            "runner": { "description": "shared-linux-1", "tag_list": ["docker", "linux"] },
            "environment": { "name": "ci" },
            "pipeline": { "id": 700, "sha": merge_sha, "ref": "refs/merge-requests/7/merge", "source": "merge_request_event" }
        }),
        json!({
            "id": 7003, "name": "infra-flaky", "stage": "test", "status": "failed",
            "allow_failure": false, "failure_reason": "runner_system_failure",
            "web_url": "https://gitlab.example/acme/shop/-/jobs/7003",
            "ref": "refs/merge-requests/7/merge",
            "pipeline": { "id": 700, "sha": merge_sha, "ref": "refs/merge-requests/7/merge", "source": "merge_request_event" }
        }),
        json!({
            "id": 7004, "name": "soft-lint", "stage": "lint", "status": "failed",
            "allow_failure": true, "failure_reason": "script_failure",
            "web_url": "https://gitlab.example/acme/shop/-/jobs/7004",
            "ref": "refs/merge-requests/7/merge",
            "pipeline": { "id": 700, "sha": merge_sha, "ref": "refs/merge-requests/7/merge", "source": "merge_request_event" }
        }),
        json!({
            "id": 7005, "name": "e2e-manual", "stage": "verify", "status": "manual",
            "allow_failure": true, "failure_reason": null,
            "web_url": "https://gitlab.example/acme/shop/-/jobs/7005",
            "ref": "refs/merge-requests/7/merge",
            "pipeline": { "id": 700, "sha": merge_sha, "ref": "refs/merge-requests/7/merge", "source": "merge_request_event" }
        }),
        json!({
            "id": 7006, "name": "expired-report", "stage": "test", "status": "success",
            "allow_failure": false, "failure_reason": null,
            "web_url": "https://gitlab.example/acme/shop/-/jobs/7006",
            "ref": "refs/merge-requests/7/merge",
            "artifacts_file": { "filename": "junit.zip", "size": 512 },
            "artifacts_expire_at": "2020-01-01T00:00:00Z",
            "pipeline": { "id": 700, "sha": merge_sha, "ref": "refs/merge-requests/7/merge", "source": "merge_request_event" }
        }),
    ]
}

fn load_bundle_json(out_dir: &Path) -> Value {
    let run_dir = fs::read_dir(out_dir)
        .expect("read out_dir")
        .map(|e| e.expect("entry").path())
        .find(|p| p.is_dir())
        .expect("one run dir");
    serde_json::from_slice(&fs::read(run_dir.join("review.json")).expect("review.json"))
        .expect("parse review.json")
}

fn assert_gitlab_ci_gaps(saved: &Value) {
    let gaps: Vec<&str> = saved["review_result"]["unresolved_questions"]
        .as_array()
        .expect("unresolved_questions")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        gaps.iter().any(
            |g| g.starts_with("CI_INFRA_FAILURE for report `infra-flaky`")
                && g.contains("https://gitlab.example/acme/shop/-/jobs/7003")
        ),
        "missing CI_INFRA_FAILURE: {gaps:?}"
    );
    assert!(
        gaps.iter().any(
            |g| g.starts_with("CI_ALLOW_FAILURE_UNVERIFIED for report `soft-lint`")
                && g.contains("https://gitlab.example/acme/shop/-/jobs/7004")
        ),
        "missing CI_ALLOW_FAILURE_UNVERIFIED: {gaps:?}"
    );
    assert!(
        gaps.iter()
            .any(|g| g.starts_with("CI_JOB_SKIPPED for report `e2e-manual`")),
        "missing CI_JOB_SKIPPED: {gaps:?}"
    );
    assert!(
        gaps.iter()
            .any(|g| g.starts_with("CI_ARTIFACT_EXPIRED for report `expired-report`")),
        "missing CI_ARTIFACT_EXPIRED: {gaps:?}"
    );
    assert!(
        !gaps.iter().any(|g| g.contains("report `unit`")),
        "matched merged-result `unit` job should have no gap: {gaps:?}"
    );
}

fn setup_merged_result_mr_state(fixture: &RepoFixture) -> (SharedState, String) {
    git_cmd(
        &fixture.work_repo,
        &["checkout", "-q", "-B", "mr-7-merge", &fixture.release_sha],
    );
    git_cmd(
        &fixture.work_repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "synthetic merge result",
            &fixture.head_sha,
        ],
    );
    let merge_sha = git_stdout(&fixture.work_repo, &["rev-parse", "HEAD"]);
    let bare_str = fixture.bare_repo.to_str().expect("bare utf-8");
    git_cmd(
        &fixture.work_repo,
        &[
            "push",
            "-q",
            bare_str,
            "mr-7-merge:refs/merge-requests/7/merge",
        ],
    );

    let state: SharedState = Arc::new(Mutex::new(MockState {
        git_root: fixture_git_root(fixture),
        expected_token: Some(CANARY_TOKEN.into()),
        git_user: Some("oauth2".into()),
        default_branch: "main".into(),
        ..MockState::default()
    }));
    {
        let mut s = state.lock().expect("mock lock");
        s.merge_requests
            .insert(7, merge_request(fixture, "opened", Some(101)));
        s.gitlab_mr_pipelines.insert(
            7,
            vec![json!({
                "id": 700,
                "sha": merge_sha,
                "ref": "refs/merge-requests/7/merge",
                "status": "failed",
                "source": "merge_request_event",
                "web_url": "https://gitlab.example/acme/shop/-/pipelines/700"
            })],
        );
        s.gitlab_pipeline_jobs
            .insert(700, gitlab_merged_result_jobs(&merge_sha));
    }
    (state, bare_str.to_owned())
}

struct GitlabCliEnv<'a> {
    cwd: &'a Path,
    data_home: &'a Path,
    cfg: &'a str,
    path_env: &'a str,
    mr_url: &'a str,
}

fn assert_gitlab_ci_target_drift(
    fixture: &RepoFixture,
    state: &SharedState,
    bare_str: &str,
    cli: &GitlabCliEnv<'_>,
    out_dir2: &Path,
) {
    // Advance target_tip (`start_sha`) on MR 7 -> stale synthetic merge commit rejected.
    git_cmd(&fixture.work_repo, &["checkout", "-q", "release"]);
    fs::write(fixture.work_repo.join("TARGET_DRIFT.md"), "moved\n").expect("write");
    git_cmd(&fixture.work_repo, &["add", "TARGET_DRIFT.md"]);
    git_cmd(&fixture.work_repo, &["commit", "-qm", "target moved"]);
    let moved_target = git_stdout(&fixture.work_repo, &["rev-parse", "HEAD"]);
    git_cmd(
        &fixture.work_repo,
        &["push", "-q", bare_str, "release:refs/heads/release"],
    );
    state
        .lock()
        .expect("mock lock")
        .merge_requests
        .get_mut(&7)
        .expect("mr 7")["diff_refs"]["start_sha"] = json!(moved_target);

    let out2 = run_sych(
        cli.cwd,
        cli.data_home,
        &[
            "review",
            cli.mr_url,
            "--ci-checks",
            "--fresh",
            "--config",
            cli.cfg,
            "--models",
            "local",
            "--semantic",
            "off",
            "--out-dir",
            out_dir2.to_str().expect("out2 utf-8"),
        ],
        cli.path_env,
        "info",
        &NO_GITLAB_ENV,
    );
    assert!(
        out2.status.success(),
        "{}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let saved2 = load_bundle_json(out_dir2);
    let gaps2: Vec<&str> = saved2["review_result"]["unresolved_questions"]
        .as_array()
        .expect("unresolved_questions")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        gaps2
            .iter()
            .any(|g| g.starts_with("CI_STALE_MERGE_RESULT for report `unit`")),
        "{gaps2:?}"
    );
}

#[test]
fn gitlab_mr_ci_checks_normalizes_merged_result_retries_infra_allow_failure_and_stale_target() {
    let fixture = create_repo_fixture();
    let (state, bare_str) = setup_merged_result_mr_state(&fixture);
    let server = spawn_mock_server(&state);
    let workspace = TempDir::new().expect("workspace");
    let cwd = workspace.path().join("outside");
    fs::create_dir_all(&cwd).expect("mkdir cwd");
    let data_home = workspace.path().join("home");
    let cfg_dir = workspace.path().join("cfg");
    fs::create_dir_all(&cfg_dir).expect("mkdir cfg");
    let cfg = write_personal_config(&cfg_dir, server.port, false);
    let cfg = cfg.to_str().expect("cfg utf-8");
    let (_, path_env) = install_fake_glab(workspace.path(), CANARY_TOKEN);
    let mr_url = format!("{}/acme/shop/-/merge_requests/7", server.base_url);
    let out_dir = workspace.path().join("bundle");

    let out = run_sych(
        &cwd,
        &data_home,
        &[
            "review",
            &mr_url,
            "--ci-checks",
            "--config",
            cfg,
            "--models",
            "local",
            "--semantic",
            "off",
            "--out-dir",
            out_dir.to_str().expect("out utf-8"),
        ],
        &path_env,
        "info",
        &NO_GITLAB_ENV,
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let saved = load_bundle_json(&out_dir);
    assert_gitlab_ci_gaps(&saved);

    let run_id = saved["review_result"]["run_id"].as_str().expect("run_id");
    let show = run_sych(
        &cwd,
        &data_home,
        &[
            "show", "--run", run_id, "--config", cfg, "--format", "markdown",
        ],
        &path_env,
        "info",
        &NO_GITLAB_ENV,
    );
    assert!(show.status.success());
    let markdown = String::from_utf8_lossy(&show.stdout);
    assert!(
        markdown.contains("## CI evidence")
            && markdown.contains("https://gitlab.example/acme/shop/-/jobs/7002")
            && markdown.contains("MERGE_RESULT")
            && markdown.contains("retried 1x"),
        "{markdown}"
    );
    assert!(
        state
            .lock()
            .expect("mock lock")
            .model_prompts
            .iter()
            .any(|(_, _, user)| {
                user.contains("unit")
                    && user.contains("https://gitlab.example/acme/shop/-/jobs/7002")
            }),
        "expected CI check data in outgoing prompts"
    );

    assert_gitlab_ci_target_drift(
        &fixture,
        &state,
        &bare_str,
        &GitlabCliEnv {
            cwd: &cwd,
            data_home: &data_home,
            cfg,
            path_env: &path_env,
            mr_url: &mr_url,
        },
        &workspace.path().join("bundle2"),
    );
}
