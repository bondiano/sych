//! GitLab merge requests, branches and comparisons (`sych review <GitLab URL>`): `glab` credentials
//! and the `oauth2` fetch user, MR description intent, GitLab blob links, fork provenance across a
//! fork network, and zero token leaks under `SYCH_LOG=debug`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::{env, fs};

use serde_json::{Value, json};
use sych_adapters::gitlab::{GitlabReader, parse_gitlab_target};
use sych_adapters::remote::RemoteChange;
use sych_core::PullRequestStatus;
use tempfile::TempDir;
use tokio::runtime::Builder;

use super::fixture::{
    RepoFixture, create_repo_fixture, extract_html_report_view, fixture_git_root, run_sych,
    write_personal_config,
};
use super::server::{CANARY_TOKEN, INLINE_BODY_SECRET, MockState, SharedState, spawn_mock_server};
use super::{verify_no_secret_leaks_anywhere, verify_prompt_intent_isolation};

/// Clears every ambient GitLab credential, so only the fake `glab` can supply one.
pub(super) const NO_GITLAB_ENV: [(&str, Option<&str>); 3] = [
    ("GITLAB_TOKEN", None),
    ("GITLAB_HOST", None),
    ("GL_HOST", None),
];

#[cfg(unix)]
pub(super) fn install_fake_glab(dir: &Path, token: &str) -> (PathBuf, String) {
    use std::os::unix::fs::PermissionsExt;

    let bin = dir.join("fake-glab-bin");
    fs::create_dir_all(&bin).expect("mkdir fake-glab-bin");
    let log = dir.join("glab-invocations.log");
    let body = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\nif [ \"$1\" = \"config\" ] && [ \"$2\" = \"get\" ] && [ \"$3\" = \"token\" ]; then\n  printf '%s\\n' '{token}'\n  exit 0\nfi\nexit 1\n",
        log.display()
    );
    let glab = bin.join("glab");
    fs::write(&glab, body).expect("write fake glab");
    fs::set_permissions(&glab, fs::Permissions::from_mode(0o755)).expect("chmod fake glab");
    let orig_path = env::var("PATH").unwrap_or_default();
    (log, format!("{}:{orig_path}", bin.display()))
}

pub(super) fn merge_request(
    fixture: &RepoFixture,
    state: &str,
    source_project: Option<u64>,
) -> Value {
    json!({
        "iid": 7,
        "state": state,
        "title": "Fix order event\u{202e} publishing",
        "description": format!(
            "Ensure Save publishes order-created atomically.\nToken sample: {INLINE_BODY_SECRET}\n"
        ),
        "source_project_id": source_project,
        "target_project_id": 101,
        "source_branch": "feat/nested/branch",
        "target_branch": "main",
        "diff_refs": {
            "base_sha": fixture.base_sha,
            // The target branch moved on after the MR branched: policy tip and diff base differ.
            "start_sha": fixture.release_sha,
            "head_sha": fixture.head_sha
        }
    })
}

fn verify_mr_bundle(out_dir: &Path, mr_url: &str, base_url: &str, fixture: &RepoFixture) -> String {
    let run_dir = fs::read_dir(out_dir)
        .expect("read out_dir")
        .map(|e| e.expect("entry").path())
        .find(|p| p.is_dir())
        .expect("one run directory");
    let saved: Value =
        serde_json::from_slice(&fs::read(run_dir.join("review.json")).expect("review.json"))
            .expect("parse review.json");
    assert_eq!(
        saved["snapshot"]["target_tip"],
        format!("sha1:{}", fixture.release_sha)
    );
    assert_eq!(
        saved["snapshot"]["diff_base"],
        format!("sha1:{}", fixture.base_sha)
    );
    assert_eq!(
        saved["snapshot"]["head"],
        format!("sha1:{}", fixture.head_sha)
    );
    assert_eq!(saved["snapshot"]["target_ref"], "main");
    assert_eq!(saved["snapshot"]["head_ref"], "feat/nested/branch");

    let target = &saved["review_result"]["target"];
    assert_eq!(target["provider"], "gitlab");
    assert_eq!(target["url"], mr_url);
    assert_eq!(target["repository"], "acme/shop");
    assert_eq!(target["pull_request"], 7);
    assert_eq!(target["pull_request_status"], "OPEN");
    assert!(target.get("fork").is_none(), "same-project MR is no fork");
    let intent = target["intent"].as_str().expect("stored MR intent");
    assert!(
        intent.contains("Ensure Save publishes order-created atomically.")
            && intent.contains("[REDACTED]")
            && !intent.contains(INLINE_BODY_SECRET)
            && !intent.contains('\u{202e}'),
        "unexpected stored intent: {intent}"
    );

    let html = fs::read_to_string(run_dir.join("report.html")).expect("report.html");
    assert_eq!(
        extract_html_report_view(&html)["header"]["code_links"],
        json!({
            "provider": "gitlab",
            "base_url": base_url,
            "repo": "acme/shop",
            "head": fixture.head_sha,
            "base": fixture.base_sha,
        })
    );
    let blob_url = format!(
        "{base_url}/acme/shop/-/blob/{}/backend/orders/store.go#L4-5",
        fixture.head_sha
    );
    let brief = fs::read_to_string(run_dir.join("fix-brief.md")).expect("fix-brief.md");
    assert!(
        brief.contains(&blob_url),
        "fix-brief.md missing {blob_url}:\n{brief}"
    );
    saved["review_result"]["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned()
}

#[cfg(unix)]
#[test]
fn glab_mr_review_stores_intent_links_gitlab_blobs_and_leaks_no_token_under_debug_logs() {
    let fixture = create_repo_fixture();
    let state: SharedState = Arc::new(Mutex::new(MockState {
        git_root: fixture_git_root(&fixture),
        expected_token: Some(CANARY_TOKEN.into()),
        git_user: Some("oauth2".into()),
        default_branch: "main".into(),
        ..MockState::default()
    }));
    state
        .lock()
        .expect("mock lock")
        .merge_requests
        .insert(7, merge_request(&fixture, "opened", Some(101)));

    let server = spawn_mock_server(&state);
    let workspace = TempDir::new().expect("workspace");
    let cwd = workspace.path().join("outside-any-git-repo");
    fs::create_dir_all(&cwd).expect("mkdir cwd");
    let data_home = workspace.path().join("home");
    let cfg_dir = workspace.path().join("cfg");
    fs::create_dir_all(&cfg_dir).expect("mkdir cfg");
    let cfg = write_personal_config(&cfg_dir, server.port, false);
    let cfg = cfg.to_str().expect("cfg utf-8");
    let (glab_log, path_env) = install_fake_glab(workspace.path(), CANARY_TOKEN);
    let mr_url = format!("{}/acme/shop/-/merge_requests/7", server.base_url);
    let out_dir = workspace.path().join("bundle");

    let out = run_sych(
        &cwd,
        &data_home,
        &[
            "review",
            &format!("{mr_url}/diffs"),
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
        "debug",
        &NO_GITLAB_ENV,
    );
    assert!(
        out.status.success(),
        "sych review failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let glab_calls = fs::read_to_string(&glab_log).expect("read glab log");
    assert!(
        glab_calls.contains("config get token --host 127.0.0.1"),
        "expected a glab token lookup, got: {glab_calls}"
    );
    assert!(
        state
            .lock()
            .expect("mock lock")
            .rest_requests
            .iter()
            .any(|r| r == "GET /api/v4/projects/101/merge_requests/7"),
        "the merge request is read by the project's numeric id"
    );

    let run_id = verify_mr_bundle(&out_dir, &mr_url, &server.base_url, &fixture);
    verify_prompt_intent_isolation(&state);

    let show = run_sych(
        &cwd,
        &data_home,
        &[
            "show", "--run", &run_id, "--config", cfg, "--format", "markdown",
        ],
        &path_env,
        "debug",
        &NO_GITLAB_ENV,
    );
    assert!(
        show.status.success(),
        "sych show failed: {}",
        String::from_utf8_lossy(&show.stderr)
    );
    let markdown = String::from_utf8_lossy(&show.stdout);
    assert!(
        markdown.contains("/acme/shop/-/blob/")
            && markdown.contains("go publish(o)")
            && markdown.contains("- merge request: !7 (**open**)"),
        "{markdown}"
    );
    verify_no_secret_leaks_anywhere(&out, &show, &cfg_dir, &data_home, &out_dir);
}

/// Merge requests by IID: a fork's (9), merged (11), closed from a deleted fork (12), without
/// `diff_refs` yet (13), locked while merging (14) and without `state` (15).
fn odd_merge_requests(fixture: &RepoFixture) -> BTreeMap<u64, Value> {
    let with = |state: &str, source: Option<u64>, iid: u64| {
        let mut mr = merge_request(fixture, state, source);
        mr["iid"] = json!(iid);
        mr
    };
    let mut no_diff = with("opened", Some(101), 13);
    no_diff["diff_refs"] = Value::Null;
    let mut stateless = with("opened", Some(101), 15);
    stateless.as_object_mut().expect("object").remove("state");
    BTreeMap::from([
        (9, with("opened", Some(202), 9)),
        (11, with("merged", Some(101), 11)),
        (12, with("closed", None, 12)),
        (13, no_diff),
        (14, with("locked", Some(101), 14)),
        (15, stateless),
    ])
}

#[test]
fn gitlab_reader_resolves_branches_compares_and_fork_merge_requests_anonymously() {
    let fixture = create_repo_fixture();
    let state: SharedState = Arc::new(Mutex::new(MockState {
        git_root: fixture_git_root(&fixture),
        default_branch: "main".into(),
        branches: [
            ("main".to_owned(), fixture.base_sha.clone()),
            ("feat/nested/branch".to_owned(), fixture.head_sha.clone()),
        ]
        .into(),
        merge_requests: odd_merge_requests(&fixture),
        ..MockState::default()
    }));
    let server = spawn_mock_server(&state);
    let rt = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let resolve = |path: &str| -> Result<RemoteChange, String> {
        let raw = format!("{}/acme/shop/-/{path}", server.base_url);
        let target = parse_gitlab_target(&raw)
            .expect("valid")
            .expect("gitlab target");
        rt.block_on(async {
            GitlabReader::new(&target.api_base, None)
                .expect("reader")
                .resolve(&target)
                .await
        })
        .map_err(|e| e.to_string())
    };

    let tree = resolve("tree/feat/nested/branch").expect("tree");
    assert_eq!(
        (tree.base_sha.as_str(), tree.head_sha.as_str()),
        (fixture.base_sha.as_str(), fixture.head_sha.as_str())
    );
    assert_eq!(
        (tree.base_ref.as_deref(), tree.fork, tree.diff_base_sha),
        (Some("main"), false, None)
    );

    let own = resolve("compare/main...feat%2Fnested%2Fbranch").expect("compare");
    assert_eq!(own.head_sha, fixture.head_sha);
    assert!(!own.fork && own.diff_base_sha.is_none());

    // A commit no branch of the project holds is a fork's, even when the project serves it.
    let fork_only = resolve(&format!("compare/main..{}", fixture.second_head_sha)).expect("sha");
    assert_eq!(fork_only.head_sha, fixture.second_head_sha);
    assert!(fork_only.fork);
    assert_eq!(
        fork_only.diff_base_sha.as_deref(),
        Some(fixture.base_sha.as_str())
    );

    let fork_mr = resolve("merge_requests/9").expect("fork MR");
    assert_eq!(
        (fork_mr.fork, fork_mr.pull_number, fork_mr.pull_status),
        (true, Some(9), Some(PullRequestStatus::Open))
    );
    assert_eq!(
        fork_mr.diff_base_sha.as_deref(),
        Some(fixture.base_sha.as_str())
    );
    assert_eq!(
        resolve("merge_requests/11").expect("merged").pull_status,
        Some(PullRequestStatus::Merged)
    );
    assert_eq!(
        resolve("merge_requests/14").expect("locked").pull_status,
        Some(PullRequestStatus::Open),
        "a locked merge request is being merged, not closed"
    );
    let stateless = resolve("merge_requests/15").expect_err("no state");
    assert!(stateless.contains("state"), "{stateless}");
    let deleted_fork = resolve("merge_requests/12").expect("closed");
    assert_eq!(
        (deleted_fork.fork, deleted_fork.pull_status),
        (true, Some(PullRequestStatus::Closed))
    );
    let no_diff = resolve("merge_requests/13").expect_err("no diff yet");
    assert!(no_diff.contains("diff_refs.start_sha"), "{no_diff}");
    assert!(
        resolve("tree/missing")
            .expect_err("unknown branch")
            .contains("404")
    );
}
