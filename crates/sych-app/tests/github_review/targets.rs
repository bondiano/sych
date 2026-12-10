//! End-to-end coverage for fork refusal, closed/merged PRs, `/tree/` & `/compare/` targets,
//! credential precedence, `OWNER/REPO#N` shorthand, pull-ref fallback, `cache prune` and flag
//! validation.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use clap::Parser;
use serde_json::{Value, json};
use sych_adapters::github::{GithubReader, Secret, parse_github_target, resolve_github_token};
use sych_app::args::{Cli, Commands};
use sych_app::commands;
use tempfile::TempDir;
use tokio::runtime::Builder;

#[cfg(unix)]
use super::fixture::install_fake_gh;
use super::fixture::{
    RepoFixture, create_repo_fixture, extract_html_report_view, fixture_git_root, git_cmd,
    run_sych, write_personal_config,
};
use super::server::{MockServer, MockState, SharedState, spawn_mock_server};

fn populate_multi_target_state(state: &SharedState, fixture: &RepoFixture) {
    let mut s = state.lock().expect("mock lock");
    s.pulls.insert(
        9,
        json!({
            "number": 9,
            "state": "open",
            "merged": false,
            "title": "Fork PR",
            "body": "From external contributor fork.",
            "head": { "sha": fixture.head_sha, "ref": "fork-branch", "repo": { "full_name": "contributor/shop" } },
            "base": { "sha": fixture.base_sha, "ref": "main", "repo": { "full_name": "acme/shop" } }
        }),
    );
    s.pulls.insert(
        10,
        json!({
            "number": 10,
            "state": "closed",
            "merged": false,
            "title": "Closed deleted-fork PR",
            "body": null,
            "head": { "sha": fixture.head_sha, "ref": "gone", "repo": null },
            "base": { "sha": fixture.base_sha, "ref": "main", "repo": { "full_name": "acme/shop" } }
        }),
    );
    s.pulls.insert(
        11,
        json!({
            "number": 11,
            "state": "closed",
            "merged": true,
            "title": "Merged PR",
            "body": "Already landed.",
            "head": { "sha": fixture.head_sha, "ref": "feat/nested/branch", "repo": { "full_name": "acme/shop" } },
            "base": { "sha": fixture.base_sha, "ref": "main", "repo": { "full_name": "acme/shop" } }
        }),
    );
    s.branches.insert("main".into(), fixture.base_sha.clone());
    s.branches
        .insert("feat/nested/branch".into(), fixture.head_sha.clone());
    // Real GitHub REST `/compare/` only serves three-dot `{base}...{head}` (404 on `{base}..{head}`).
    s.compares.insert(
        "release...feat/nested/branch".into(),
        json!({
            "status": "diverged",
            "base_commit": { "sha": fixture.release_sha },
            "merge_base_commit": { "sha": fixture.base_sha },
            "commits": [{ "sha": fixture.head_sha }]
        }),
    );
    for fork_spec in [
        format!("main...{}", fixture.second_head_sha),
        format!(
            "acme:{}...acme:{}",
            fixture.base_sha, fixture.second_head_sha
        ),
    ] {
        s.compares.insert(
            fork_spec,
            json!({
                "status": "ahead",
                "base_commit": { "sha": fixture.base_sha },
                "merge_base_commit": { "sha": fixture.base_sha },
                "commits": [{ "sha": fixture.second_head_sha }]
            }),
        );
    }
}

struct MultiEnv<'a> {
    workspace: &'a Path,
    cwd: &'a Path,
    home: &'a Path,
    cfg_str: &'a str,
    path_env: &'a str,
    server: &'a MockServer,
    fixture: &'a RepoFixture,
    state: &'a SharedState,
}

fn verify_fork_pr(env: &MultiEnv<'_>) {
    // PR #9 AND `/compare/` URLs targeting unverified fork-network commit SHAs (bare or `{owner}:{sha}`)
    // must all set `fork = true` and refuse targeted execution profiles.
    for fork_url in [
        format!("{}/acme/shop/pull/9", env.server.base_url),
        format!(
            "{}/acme/shop/compare/main...{}",
            env.server.base_url, env.fixture.second_head_sha
        ),
        format!(
            "{}/acme/shop/compare/acme:{}...acme:{}",
            env.server.base_url, env.fixture.base_sha, env.fixture.second_head_sha
        ),
    ] {
        let fork_out = run_sych(
            env.cwd,
            env.home,
            &[
                "review",
                &fork_url,
                "--config",
                env.cfg_str,
                "--models",
                "fake",
                "--semantic",
                "off",
            ],
            env.path_env,
            "error",
            &[],
        );
        assert!(
            fork_out.status.success(),
            "fork review failed for {fork_url}: {}",
            String::from_utf8_lossy(&fork_out.stderr)
        );
        let fork_json: Value = serde_json::from_slice(&fork_out.stdout).expect("fork json");
        assert_eq!(
            fork_json["review_result"]["target"]["fork"], true,
            "expected fork=true for {fork_url}"
        );
        let questions = fork_json["review_result"]["unresolved_questions"]
            .as_array()
            .expect("questions");
        assert!(
            questions.iter().any(|q| {
                let s = q.as_str().unwrap_or_default();
                s.contains("EXECUTION_REFUSED") && s.contains("fork")
            }),
            "expected EXECUTION_REFUSED for {fork_url}: {questions:?}"
        );
    }
}

fn verify_closed_and_merged_prs(env: &MultiEnv<'_>) {
    for (num, expected_enum, expected_word) in
        [(10_u64, "CLOSED", "closed"), (11_u64, "MERGED", "merged")]
    {
        env.state.lock().expect("mock lock").discovery_calls = 0;
        let url = format!("{}/acme/shop/pull/{num}", env.server.base_url);
        let bundle_dir = env.workspace.join(format!("bundle-{num}"));
        let bundle_str = bundle_dir.to_str().expect("bundle_dir utf-8");
        let bundle_out = run_sych(
            env.cwd,
            env.home,
            &[
                "review",
                &url,
                "--config",
                env.cfg_str,
                "--models",
                "local",
                "--semantic",
                "off",
                "--out-dir",
                bundle_str,
            ],
            env.path_env,
            "error",
            &[],
        );
        assert!(bundle_out.status.success());
        let run_dir = fs::read_dir(&bundle_dir)
            .expect("read bundle_dir")
            .map(|e| e.expect("dir entry").path())
            .find(|p| p.is_dir())
            .expect("a run directory");
        let review_doc: Value =
            serde_json::from_slice(&fs::read(run_dir.join("review.json")).expect("review.json"))
                .expect("parse review.json");
        assert_eq!(
            review_doc["review_result"]["target"]["pull_request_status"],
            expected_enum
        );
        if num == 10 {
            assert_eq!(review_doc["review_result"]["target"]["fork"], true);
        }

        let html = fs::read_to_string(run_dir.join("report.html")).expect("report.html");
        let html_view = extract_html_report_view(&html);
        assert_eq!(
            html_view["header"]["target"]["pull_request_status"],
            expected_enum
        );
        let brief = fs::read_to_string(run_dir.join("fix-brief.md")).expect("fix-brief.md");
        assert!(brief.contains(&format!("({expected_word} pull request)")));

        let run_id = review_doc["review_result"]["run_id"]
            .as_str()
            .expect("run_id");
        let md_out = run_sych(
            env.cwd,
            env.home,
            &[
                "show",
                "--run",
                run_id,
                "--config",
                env.cfg_str,
                "--format",
                "markdown",
            ],
            env.path_env,
            "error",
            &[],
        );
        let md = String::from_utf8(md_out.stdout).expect("md utf-8");
        assert!(md.contains(&format!("**{expected_word}**")));
    }
}

struct CwdGuard(PathBuf);

impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = env::set_current_dir(&self.0);
    }
}

fn verify_tty_and_tree_compare_targets(env: &MultiEnv<'_>) {
    let tty_dir = env.workspace.join("tty-cwd");
    fs::create_dir_all(&tty_dir).expect("mkdir tty-cwd");
    let tty_res = {
        let _cwd_guard = CwdGuard(env::current_dir().expect("cwd"));
        env::set_current_dir(&tty_dir).expect("chdir tty-cwd");
        let in_proc_token = resolve_github_token("127.0.0.1").map(|s| s.expose().to_owned());
        env.state.lock().expect("mock lock").expected_token = in_proc_token;
        let tty_cli = Cli::parse_from([
            "sych",
            "review",
            &format!("{}/acme/shop/pull/11", env.server.base_url),
            "--config",
            env.cfg_str,
            "--models",
            "fake",
            "--semantic",
            "off",
        ]);
        let Commands::Review(tty_args) = tty_cli.command else {
            panic!("expected review");
        };
        let res = commands::review::run_with_tty(&tty_args, true);
        env.state.lock().expect("mock lock").expected_token = None;
        res
    };
    assert_eq!(tty_res.expect("tty run"), ExitCode::SUCCESS);
    assert!(tty_dir.join(".sych-output/.gitignore").is_file());

    let tree_url = format!("{}/acme/shop/tree/feat/nested/branch", env.server.base_url);
    let tree_out = run_sych(
        env.cwd,
        env.home,
        &["review", &tree_url, "--models", "fake", "--semantic", "off"],
        env.path_env,
        "error",
        &[],
    );
    assert!(tree_out.status.success());
    let tree_json: Value = serde_json::from_slice(&tree_out.stdout).expect("tree json");
    assert_eq!(
        tree_json["snapshot"]["target_tip"],
        format!("sha1:{}", env.fixture.base_sha)
    );
    assert_eq!(
        tree_json["snapshot"]["head"],
        format!("sha1:{}", env.fixture.head_sha)
    );
    assert_eq!(tree_json["snapshot"]["head_ref"], "feat/nested/branch");

    for (dots, expected_kind, expected_diff_base) in [
        ("...", "MERGE_BASE", &env.fixture.base_sha),
        ("..", "EXPLICIT_DIFF_BASE", &env.fixture.release_sha),
    ] {
        let cmp_url = format!(
            "{}/acme/shop/compare/release{dots}feat/nested/branch",
            env.server.base_url
        );
        let cmp_out = run_sych(
            env.cwd,
            env.home,
            &["review", &cmp_url, "--models", "fake", "--semantic", "off"],
            env.path_env,
            "error",
            &[],
        );
        assert!(cmp_out.status.success());
        let cmp_json: Value = serde_json::from_slice(&cmp_out.stdout).expect("cmp json");
        assert_eq!(cmp_json["snapshot"]["comparison"], expected_kind);
        assert_eq!(
            cmp_json["snapshot"]["target_tip"],
            format!("sha1:{}", env.fixture.release_sha)
        );
        assert_eq!(
            cmp_json["snapshot"]["diff_base"],
            format!("sha1:{expected_diff_base}")
        );
        assert_ne!(cmp_json["review_result"]["target"]["fork"], json!(true));
    }
}

fn verify_credentials_and_shorthand(env: &MultiEnv<'_>) -> &'static str {
    let token_val = "ghp_FromGhTokenEnvPriority11111111111111";
    env.state.lock().expect("mock lock").expected_token = Some(token_val.into());
    let tree_url = format!("{}/acme/shop/tree/feat/nested/branch", env.server.base_url);
    // Without matching `GH_HOST` or `gh auth token`, ambient `GH_TOKEN` is never sent over plain
    // HTTP to `127.0.0.1` (server rejects anonymous request with 401 -> exit 4).
    let unscoped_loopback = run_sych(
        env.cwd,
        env.home,
        &["review", &tree_url, "--models", "fake", "--semantic", "off"],
        env.path_env,
        "error",
        &[("GH_TOKEN", Some(token_val))],
    );
    assert_eq!(unscoped_loopback.status.code(), Some(4));

    let gh_priority_out = run_sych(
        env.cwd,
        env.home,
        &["review", &tree_url, "--models", "fake", "--semantic", "off"],
        env.path_env,
        "error",
        &[
            ("GH_HOST", Some("127.0.0.1")),
            ("GH_TOKEN", Some(token_val)),
            (
                "GITHUB_TOKEN",
                Some("ghp_WrongFallbackToken222222222222222"),
            ),
        ],
    );
    assert!(gh_priority_out.status.success());

    let shorthand = parse_github_target("acme/shop#11")
        .expect("shorthand valid")
        .expect("remote target");
    let rt = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let resolved_shorthand = rt
        .block_on(async {
            let reader = GithubReader::new(
                &format!("{}/api/v3", env.server.base_url),
                Some(Secret::new(token_val.into())),
            )
            .expect("reader");
            reader.resolve(&shorthand).await
        })
        .expect("resolve shorthand");
    assert_eq!(resolved_shorthand.pull_number, Some(11));
    assert_eq!(resolved_shorthand.head_sha, env.fixture.head_sha);
    token_val
}

fn verify_fallback_prune_and_flags(env: &MultiEnv<'_>, token_val: &str) {
    git_cmd(
        &env.fixture.bare_repo,
        &["config", "uploadpack.allowReachableSHA1InWant", "false"],
    );
    git_cmd(
        &env.fixture.bare_repo,
        &["config", "uploadpack.allowAnySHA1InWant", "false"],
    );
    env.state.lock().expect("mock lock").pulls.insert(
        7,
        json!({
            "number": 7,
            "state": "open",
            "merged": false,
            "title": "PR via pull ref fallback",
            "body": "",
            "head": { "sha": env.fixture.second_head_sha, "ref": "pr-8-branch", "repo": { "full_name": "acme/shop" } },
            "base": { "sha": env.fixture.base_sha, "ref": "main", "repo": { "full_name": "acme/shop" } }
        }),
    );
    git_cmd(
        &env.fixture.work_repo,
        &[
            "push",
            "-qf",
            env.fixture.bare_repo.to_str().expect("bare utf-8"),
            "pr-8-branch:refs/pull/7/head",
        ],
    );
    let fallback_home = env.workspace.join("fallback-home");
    let pr7_url = format!("{}/acme/shop/pull/7", env.server.base_url);
    let fallback_out = run_sych(
        env.cwd,
        &fallback_home,
        &["review", &pr7_url, "--models", "fake", "--semantic", "off"],
        env.path_env,
        "error",
        &[
            ("GH_HOST", Some("127.0.0.1")),
            ("GITHUB_TOKEN", Some(token_val)),
        ],
    );
    assert!(fallback_out.status.success());

    let fb_mirror = fallback_home
        .join("xdg-data/sych/mirrors")
        .join(format!("127.0.0.1_{}", env.server.port))
        .join("acme__shop.git");
    assert!(fb_mirror.is_dir());
    let keep_recent = run_sych(
        env.cwd,
        &fallback_home,
        &["cache", "prune"],
        env.path_env,
        "error",
        &[],
    );
    assert!(keep_recent.status.success() && fb_mirror.is_dir());
    fs::write(fb_mirror.join("sych-last-used"), "0").expect("expire mirror marker");
    let pruned_old = run_sych(
        env.cwd,
        &fallback_home,
        &["cache", "prune"],
        env.path_env,
        "error",
        &[],
    );
    assert!(pruned_old.status.success() && !fb_mirror.exists());

    let work_str = env.fixture.work_repo.to_str().expect("work_repo utf-8");
    for bad_args in [
        &["review", &pr7_url, "--staged"][..],
        &["review", &pr7_url, "--worktree"][..],
        &["review", &pr7_url, "--repo", work_str][..],
        &["review", "http://ghe.corp.example/acme/shop/pull/1"][..],
        &["review", "acme/shop#0"][..],
    ] {
        let bad = run_sych(env.cwd, env.home, bad_args, env.path_env, "error", &[]);
        assert_eq!(
            bad.status.code(),
            Some(2),
            "expected exit 2 for {bad_args:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn fork_closed_merged_tree_compare_anonymous_and_flag_validation_work_end_to_end() {
    let fixture = create_repo_fixture();
    let state: SharedState = Arc::new(Mutex::new(MockState {
        git_root: fixture_git_root(&fixture),
        expected_token: None,
        default_branch: "main".into(),
        ..MockState::default()
    }));
    populate_multi_target_state(&state, &fixture);

    let server = spawn_mock_server(&state);
    let workspace = TempDir::new().expect("workspace");
    let cwd = workspace.path().join("cwd");
    fs::create_dir_all(&cwd).expect("mkdir cwd");
    let home = workspace.path().join("home");
    let cfg_dir = workspace.path().join("cfg");
    fs::create_dir_all(&cfg_dir).expect("mkdir cfg");
    let cfg_path = write_personal_config(&cfg_dir, server.port, true);
    let (_, unauth_path_env) = install_fake_gh(workspace.path(), None);

    let env = MultiEnv {
        workspace: workspace.path(),
        cwd: &cwd,
        home: &home,
        cfg_str: cfg_path.to_str().expect("cfg utf-8"),
        path_env: &unauth_path_env,
        server: &server,
        fixture: &fixture,
        state: &state,
    };
    verify_fork_pr(&env);
    verify_closed_and_merged_prs(&env);
    verify_tty_and_tree_compare_targets(&env);
    let token_val = verify_credentials_and_shorthand(&env);
    verify_fallback_prune_and_flags(&env, token_val);
}
