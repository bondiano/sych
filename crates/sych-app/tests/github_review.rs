//! End-to-end tests for reviewing GitHub pull requests, branches and comparisons without a GitHub
//! App (`sych review <URL | OWNER/REPO#N>`): credential resolution (`GH_TOKEN`, `GITHUB_TOKEN`,
//! `gh auth token`, anonymous), local clone alternates reuse with zero clone writes or redundant
//! object fetches, PR intent redaction/isolation, fork execution refusal, closed/merged PR
//! reporting, GitHub blob links, and zero token leaks under `SYCH_LOG=debug`; GitLab targets share
//! the harness (`github_review/gitlab.rs`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempfile::TempDir;

#[cfg(unix)]
use fixture::install_fake_gh;
use fixture::{
    RepoFixture, assert_no_secret_bytes, collect_all_files, create_repo_fixture,
    extract_html_report_view, fixture_git_root, git_cmd, git_stdout, run_sych,
    write_personal_config,
};
use server::{
    CANARY_TOKEN, INLINE_BODY_SECRET, MockState, SharedState, base64_encode, spawn_mock_server,
};

#[path = "github_review/fixture.rs"]
mod fixture;
#[path = "github_review/gitlab.rs"]
mod gitlab;
#[path = "github_review/gitlab_ci.rs"]
mod gitlab_ci;
#[path = "github_review/regressions.rs"]
mod regressions;
#[path = "github_review/server.rs"]
mod server;
#[path = "github_review/targets.rs"]
mod targets;

fn verify_prompt_intent_isolation(state: &SharedState) {
    let s = state.lock().expect("mock lock");
    let mut saw_discovery = false;
    let mut saw_verifier = false;
    let mut saw_audit = false;
    for (schema, system, user) in &s.model_prompts {
        let is_audit = system.contains("risk auditor");
        let has_intent = user.contains("Ensure Save publishes order-created atomically.");
        assert!(
            !user.contains(INLINE_BODY_SECRET),
            "unredacted secret sent to model"
        );
        if matches!(schema.as_str(), "review" | "discovery") && !is_audit {
            assert!(has_intent, "discovery prompt missing PR intent:\n{user}");
            saw_discovery = true;
        } else {
            assert!(
                !has_intent,
                "{schema} (audit={is_audit}) must NEVER see PR intent:\n{user}"
            );
            if schema == "candidate_verdicts" {
                saw_verifier = true;
            }

            if is_audit {
                saw_audit = true;
            }
        }
    }
    assert!(saw_discovery && saw_verifier && saw_audit);
}

fn verify_pr_bundle(out_dir: &Path, pr_url: &str, base_url: &str, fixture: &RepoFixture) -> String {
    let run_dirs: Vec<_> = fs::read_dir(out_dir)
        .expect("read out_dir")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.is_dir())
        .collect();
    assert_eq!(run_dirs.len(), 1);
    let run_dir = &run_dirs[0];
    let saved: Value =
        serde_json::from_slice(&fs::read(run_dir.join("review.json")).expect("review.json"))
            .expect("parse review.json");

    assert_eq!(
        saved["snapshot"]["target_tip"],
        format!("sha1:{}", fixture.base_sha)
    );
    assert_eq!(
        saved["snapshot"]["head"],
        format!("sha1:{}", fixture.head_sha)
    );
    assert_eq!(saved["snapshot"]["target_ref"], "main");
    assert_eq!(saved["snapshot"]["head_ref"], "feat/nested/branch");

    let target = &saved["review_result"]["target"];
    assert_eq!(target["url"], pr_url);
    assert_eq!(target["pull_request"], 7);
    assert_eq!(target["pull_request_status"], "OPEN");
    let stored_intent = target["intent"].as_str().expect("stored PR intent");
    assert!(
        stored_intent.contains("Fix order event publishing")
            && stored_intent.contains("Ensure Save publishes order-created atomically.")
            && stored_intent.contains("[REDACTED]"),
        "unexpected stored intent: {stored_intent}"
    );
    assert!(!stored_intent.contains(INLINE_BODY_SECRET));
    assert!(!stored_intent.contains('\u{202e}'));

    let expected_blob_url = format!(
        "{base_url}/acme/shop/blob/{}/backend/orders/store.go#L4-L5",
        fixture.head_sha
    );
    let html = fs::read_to_string(run_dir.join("report.html")).expect("report.html");
    let html_view = extract_html_report_view(&html);
    assert_eq!(
        html_view["header"]["code_links"],
        json!({
            "provider": "github",
            "base_url": base_url,
            "repo": "acme/shop",
            "head": fixture.head_sha,
            "base": fixture.base_sha,
        })
    );
    assert!(
        html_view["findings"][0]["anchors"][0]["excerpt"]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("go publish(o)"),
        "HTML report view missing pinned excerpt: {}",
        html_view["findings"][0]
    );
    let brief = fs::read_to_string(run_dir.join("fix-brief.md")).expect("fix-brief.md");
    assert!(
        brief.contains(&expected_blob_url),
        "fix-brief.md missing blob link {expected_blob_url}:\n{brief}"
    );
    saved["review_result"]["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned()
}

fn verify_no_secret_leaks_anywhere(
    review_out: &Output,
    show_out: &Output,
    cfg_dir: &Path,
    data_home: &Path,
    out_dir: &Path,
) {
    let basic_encoded = base64_encode(format!("x-access-token:{CANARY_TOKEN}").as_bytes());
    let gitlab_basic = base64_encode(format!("oauth2:{CANARY_TOKEN}").as_bytes());
    let secrets = [
        CANARY_TOKEN,
        basic_encoded.as_str(),
        gitlab_basic.as_str(),
        INLINE_BODY_SECRET,
        "ghp_BoundaryCut",
    ];
    assert_no_secret_bytes("review stdout", &review_out.stdout, &secrets);
    assert_no_secret_bytes(
        "review stderr (SYCH_LOG=debug)",
        &review_out.stderr,
        &secrets,
    );
    assert_no_secret_bytes("show stdout", &show_out.stdout, &secrets);
    assert_no_secret_bytes("show stderr", &show_out.stderr, &secrets);

    let mut stored_files = Vec::new();
    collect_all_files(cfg_dir, &mut stored_files);
    collect_all_files(data_home, &mut stored_files);
    collect_all_files(out_dir, &mut stored_files);
    assert!(
        stored_files
            .iter()
            .any(|p| p.file_name().and_then(|n| n.to_str()) == Some("sych.db")),
        "expected sych.db in scanned paths: {stored_files:?}"
    );
    assert!(
        stored_files
            .iter()
            .any(|p| p.file_name().and_then(|n| n.to_str()) == Some("sych-last-used")),
        "expected mirror sych-last-used marker in scanned paths: {stored_files:?}"
    );
    for file in &stored_files {
        let bytes = fs::read(file).expect("read stored file");
        assert_no_secret_bytes(&file.display().to_string(), &bytes, &secrets);
    }
}

#[cfg(unix)]
#[test]
fn gh_cli_pr_review_stores_redacted_intent_links_blobs_and_leaks_no_token_under_debug_logs() {
    let fixture = create_repo_fixture();
    let state: SharedState = Arc::new(Mutex::new(MockState {
        git_root: fixture_git_root(&fixture),
        expected_token: Some(CANARY_TOKEN.into()),
        default_branch: "main".into(),
        ..MockState::default()
    }));
    let body_prefix = format!(
        "Ensure Save publishes order-created atomically.\nToken sample: {INLINE_BODY_SECRET}\n"
    );
    let pad = "p".repeat(7853);
    let pr_body = format!("{body_prefix}{pad} ghp_BoundaryCutSecret214ABCDEF9876543210");
    state.lock().expect("mock lock").pulls.insert(
        7,
        json!({
            "number": 7,
            "state": "open",
            "merged": false,
            "draft": false,
            "title": "Fix order event\u{202e} publishing",
            "body": pr_body,
            "head": { "sha": fixture.head_sha, "ref": "feat/nested/branch", "repo": { "full_name": "acme/shop" } },
            "base": { "sha": fixture.base_sha, "ref": "main", "repo": { "full_name": "acme/shop" } }
        }),
    );

    let server = spawn_mock_server(&state);
    let workspace = TempDir::new().expect("workspace");
    let empty_cwd = workspace.path().join("outside-any-git-repo");
    fs::create_dir_all(&empty_cwd).expect("mkdir empty_cwd");
    let data_home = workspace.path().join("home");
    let cfg_dir = workspace.path().join("cfg");
    fs::create_dir_all(&cfg_dir).expect("mkdir cfg");
    let cfg_path = write_personal_config(&cfg_dir, server.port, false);
    let (gh_log, path_env) = install_fake_gh(workspace.path(), Some(CANARY_TOKEN));

    let pr_url = format!("{}/acme/shop/pull/7", server.base_url);
    let out_dir = workspace.path().join("bundle");
    let cfg_str = cfg_path.to_str().expect("cfg_path utf-8");
    let out_str = out_dir.to_str().expect("out_dir utf-8");
    let out = run_sych(
        &empty_cwd,
        &data_home,
        &[
            "review",
            &pr_url,
            "--config",
            cfg_str,
            "--models",
            "local",
            "--semantic",
            "off",
            "--out-dir",
            out_str,
        ],
        &path_env,
        "debug",
        &[],
    );
    assert!(
        out.status.success(),
        "sych review failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let gh_calls = fs::read_to_string(&gh_log).expect("read gh log");
    assert!(
        gh_calls.contains("auth token --hostname 127.0.0.1"),
        "expected gh auth token call, got: {gh_calls}"
    );

    let run_id = verify_pr_bundle(&out_dir, &pr_url, &server.base_url, &fixture);
    verify_prompt_intent_isolation(&state);

    let show_md = run_sych(
        &empty_cwd,
        &data_home,
        &[
            "show", "--run", &run_id, "--config", cfg_str, "--format", "markdown",
        ],
        &path_env,
        "debug",
        &[],
    );
    assert!(
        show_md.status.success(),
        "sych show failed: {}",
        String::from_utf8_lossy(&show_md.stderr)
    );
    let md_text = String::from_utf8(show_md.stdout.clone()).expect("md utf-8");
    let expected_blob_url = format!(
        "{}/acme/shop/blob/{}/backend/orders/store.go#L4-L5",
        server.base_url, fixture.head_sha
    );
    assert!(md_text.contains(&expected_blob_url) && md_text.contains("go publish(o)"));
    verify_no_secret_leaks_anywhere(&out, &show_md, &cfg_dir, &data_home, &out_dir);
}

fn setup_local_clone(workspace: &Path, fixture: &RepoFixture, base_url: &str) -> PathBuf {
    let clone_dir = workspace.join("local-clone");
    fs::create_dir_all(&clone_dir).expect("mkdir clone");
    git_cmd(&clone_dir, &["init", "-q", "-b", "main"]);
    let remote_url = format!("{base_url}/acme/shop.git");
    git_cmd(&clone_dir, &["remote", "add", "origin", &remote_url]);
    git_cmd(
        &clone_dir,
        &[
            "fetch",
            "-q",
            fixture.bare_repo.to_str().expect("bare utf-8"),
            "refs/heads/main:refs/remotes/origin/main",
            "refs/heads/feat/nested/branch:refs/remotes/origin/feat",
        ],
    );
    git_cmd(
        &clone_dir,
        &["checkout", "-q", "-B", "main", "refs/remotes/origin/main"],
    );
    fs::write(clone_dir.join("LOCAL_UNTRACKED.txt"), "dirty\n").expect("dirty file");
    clone_dir
}

fn verify_pack_excludes_clone_objects(mirror: &Path, clone_dir: &Path, base_sha: &str) {
    let baseline_blob_oid = git_stdout(
        clone_dir,
        &[
            "rev-parse",
            &format!("{base_sha}:backend/orders/baseline.txt"),
        ],
    );
    let pack_dir = mirror.join("objects/pack");
    if !pack_dir.is_dir() {
        return;
    }

    for entry in fs::read_dir(&pack_dir).expect("read pack dir").flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("idx") {
            let idx_str = p.to_str().expect("idx path utf-8");
            let pack_listing = git_stdout(mirror, &["verify-pack", "-v", idx_str]);
            assert!(
                !pack_listing.contains(base_sha),
                "base_sha already in local clone must not be fetched in pack:\n{pack_listing}"
            );
            assert!(
                !pack_listing.contains(&baseline_blob_oid),
                "unchanged blob already in local clone must not be fetched in pack:\n{pack_listing}"
            );
        }
    }
}

fn populate_alternates_prs(state: &SharedState, fixture: &RepoFixture) {
    let mut s = state.lock().expect("mock lock");
    s.pulls.insert(
        7,
        json!({
            "number": 7,
            "state": "open",
            "merged": false,
            "title": "PR 7 already in clone",
            "body": "Both base and head are already in the local clone.",
            "head": { "sha": fixture.head_sha, "ref": "feat/nested/branch", "repo": { "full_name": "acme/shop" } },
            "base": { "sha": fixture.base_sha, "ref": "main", "repo": { "full_name": "acme/shop" } }
        }),
    );
    s.pulls.insert(
        8,
        json!({
            "number": 8,
            "state": "open",
            "merged": false,
            "title": "PR 8 only head is remote",
            "body": "Base is in local clone; second head is only on remote.",
            "head": { "sha": fixture.second_head_sha, "ref": "pr-8-branch", "repo": { "full_name": "acme/shop" } },
            "base": { "sha": fixture.base_sha, "ref": "main", "repo": { "full_name": "acme/shop" } }
        }),
    );
}

#[cfg(unix)]
#[test]
fn local_clone_reuses_objects_via_alternates_without_writing_clone_refs_or_refetching_known_objects()
 {
    let fixture = create_repo_fixture();
    let state: SharedState = Arc::new(Mutex::new(MockState {
        git_root: fixture_git_root(&fixture),
        expected_token: Some(CANARY_TOKEN.into()),
        default_branch: "main".into(),
        ..MockState::default()
    }));
    populate_alternates_prs(&state, &fixture);

    let server = spawn_mock_server(&state);
    let workspace = TempDir::new().expect("workspace");
    let (_, path_env) = install_fake_gh(workspace.path(), Some(CANARY_TOKEN));
    let clone_dir = setup_local_clone(workspace.path(), &fixture, &server.base_url);
    let refs_before = git_stdout(&clone_dir, &["for-each-ref"]);
    let status_before = git_stdout(&clone_dir, &["status", "--porcelain"]);

    // Case A: Both base_sha and head_sha are already in `clone_dir` -> zero Git HTTP traffic!
    let home_a = workspace.path().join("home-a");
    let pr7_url = format!("{}/acme/shop/pull/7", server.base_url);
    let out7 = run_sych(
        &clone_dir,
        &home_a,
        &["review", &pr7_url, "--models", "fake", "--semantic", "off"],
        &path_env,
        "info",
        &[],
    );
    assert!(out7.status.success());
    assert!(
        !String::from_utf8_lossy(&out7.stderr).contains("reviewing committed changes only"),
        "remote review must not emit local dirty worktree warning"
    );
    assert_eq!(git_stdout(&clone_dir, &["for-each-ref"]), refs_before);
    assert_eq!(
        git_stdout(&clone_dir, &["status", "--porcelain"]),
        status_before
    );
    {
        let s = state.lock().expect("mock lock");
        assert_eq!((s.info_refs_requests, s.upload_pack_posts), (0, 0));
    }

    let mirror_a = home_a
        .join("xdg-data/sych/mirrors")
        .join(format!("127.0.0.1_{}", server.port))
        .join("acme__shop.git");
    let alternates_a =
        fs::read_to_string(mirror_a.join("objects/info/alternates")).expect("alternates file");
    assert!(Path::new(alternates_a.trim()).ends_with(".git/objects"));

    // Case B: SCP-style SSH remote (`git@127.0.0.1:Acme/Shop.git`), `base_sha` in clone, `head2_sha` remote.
    git_cmd(
        &clone_dir,
        &["remote", "set-url", "origin", "git@127.0.0.1:Acme/Shop.git"],
    );
    let home_b = workspace.path().join("home-b");
    let pr8_url = format!("{}/acme/shop/pull/8", server.base_url);
    let out8 = run_sych(
        &clone_dir,
        &home_b,
        &["review", &pr8_url, "--models", "fake", "--semantic", "off"],
        &path_env,
        "info",
        &[],
    );
    assert!(out8.status.success());
    assert_eq!(git_stdout(&clone_dir, &["for-each-ref"]), refs_before);
    assert_eq!(
        git_stdout(&clone_dir, &["status", "--porcelain"]),
        status_before
    );
    {
        let s = state.lock().expect("mock lock");
        assert_eq!(s.upload_pack_posts, 1);
        assert!(s.upload_pack_bodies[0].contains(&format!("have {}", fixture.base_sha)));
    }
    let mirror_b = home_b
        .join("xdg-data/sych/mirrors")
        .join(format!("127.0.0.1_{}", server.port))
        .join("acme__shop.git");
    verify_pack_excludes_clone_objects(&mirror_b, &clone_dir, &fixture.base_sha);
}
