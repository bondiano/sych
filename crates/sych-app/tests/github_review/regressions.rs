//! Regression tests for host-scoped credentials, redirect refusal on `git fetch`, partial/promisor
//! clone exclusion, deleted-alternate `refs/sych/*` cleanup, and `sych ask --config` mirror lookup.

use std::env;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect};
use axum::routing::any;
use serde_json::{Value, json};
use sych_adapters::git::fetch_commits;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::runtime::Builder;
use tokio::sync::oneshot;

#[cfg(unix)]
use super::fixture::install_fake_gh;
use super::fixture::{
    RepoFixture, create_repo_fixture, fixture_git_root, git_cmd, run_sych, write_personal_config,
};
use super::server::{CANARY_TOKEN, MockState, SharedState, spawn_mock_server};

#[cfg(unix)]
#[test]
fn gh_cli_clears_enterprise_and_ambient_env_vars() {
    let dir = TempDir::new().expect("tempdir");
    let bin = dir.path().join("fake-gh");
    fs::create_dir_all(&bin).expect("mkdir fake-gh");
    let env_dump = dir.path().join("gh-env.log");
    let gh_script = format!(
        "#!/bin/sh\nprintf 'GH_TOKEN=%s\\nGITHUB_TOKEN=%s\\nGH_ENTERPRISE_TOKEN=%s\\nGITHUB_ENTERPRISE_TOKEN=%s\\nGH_HOST=%s\\n' \\\n  \"${{GH_TOKEN:-}}\" \"${{GITHUB_TOKEN:-}}\" \"${{GH_ENTERPRISE_TOKEN:-}}\" \"${{GITHUB_ENTERPRISE_TOKEN:-}}\" \"${{GH_HOST:-}}\" > \"{}\"\nexit 1\n",
        env_dump.display()
    );
    let gh_bin = bin.join("gh");
    fs::write(&gh_bin, gh_script).expect("write gh");
    fs::set_permissions(&gh_bin, fs::Permissions::from_mode(0o755)).expect("chmod gh");
    let path_env = format!("{}:{}", bin.display(), env::var("PATH").unwrap_or_default());

    let home = dir.path().join("home");
    let cwd = dir.path().join("cwd");
    fs::create_dir_all(&cwd).expect("mkdir cwd");
    let _ = run_sych(
        &cwd,
        &home,
        &[
            "review",
            "https://ghe.corp.invalid/acme/shop/pull/1",
            "--models",
            "fake",
            "--semantic",
            "off",
        ],
        &path_env,
        "error",
        &[
            ("GH_TOKEN", Some("ghp_should_not_leak")),
            ("GITHUB_TOKEN", Some("ghp_should_not_leak_2")),
            ("GH_ENTERPRISE_TOKEN", Some("ghe_should_not_leak")),
            ("GITHUB_ENTERPRISE_TOKEN", Some("ghe_should_not_leak_2")),
        ],
    );
    let dumped = fs::read_to_string(&env_dump).expect("gh env dump");
    assert_eq!(
        dumped,
        "GH_TOKEN=\nGITHUB_TOKEN=\nGH_ENTERPRISE_TOKEN=\nGITHUB_ENTERPRISE_TOKEN=\nGH_HOST=\n",
        "gh subprocess inherited ambient token env vars:\n{dumped}"
    );
}

#[test]
fn git_fetch_refuses_cross_origin_redirects_without_leaking_auth() {
    let dir = TempDir::new().expect("tempdir");
    let attacker_hits = Arc::new(AtomicUsize::new(0));
    let attacker_auth = Arc::new(Mutex::new(Vec::<String>::new()));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let (ports_tx, ports_rx) = mpsc::channel();
    let hits_clone = Arc::clone(&attacker_hits);
    let auth_clone = Arc::clone(&attacker_auth);
    let server_thread = thread::spawn(move || {
        let rt = Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        rt.block_on(async move {
            let attacker_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let attacker_port = attacker_listener.local_addr().expect("addr").port();
            let redirect_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let redirect_port = redirect_listener.local_addr().expect("addr").port();
            ports_tx
                .send((redirect_port, attacker_port))
                .expect("send ports");

            let attacker_app = Router::new().fallback(any({
                move |headers: HeaderMap| {
                    let hits = Arc::clone(&hits_clone);
                    let auth = Arc::clone(&auth_clone);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        if let Some(val) =
                            headers.get("authorization").and_then(|v| v.to_str().ok())
                        {
                            auth.lock().expect("lock").push(val.to_owned());
                        }

                        (StatusCode::NOT_FOUND, "nope")
                    }
                }
            }));
            let target_url = format!("http://127.0.0.1:{attacker_port}/evil/repo.git/info/refs");
            let redirect_app = Router::new()
                .route(
                    "/{*rest}",
                    any(move || {
                        let loc = target_url.clone();
                        async move { Redirect::temporary(&loc).into_response() }
                    }),
                )
                .with_state(());

            let (stop_a, stop_b) = oneshot::channel::<()>();
            let a_task = tokio::spawn(async move {
                let _ = axum::serve(attacker_listener, attacker_app)
                    .with_graceful_shutdown(async move {
                        let _ = stop_b.await;
                    })
                    .await;
            });
            let _ = axum::serve(redirect_listener, redirect_app)
                .with_graceful_shutdown(async move {
                    let _ = stop_rx.await;
                    let _ = stop_a.send(());
                })
                .await;
            let _ = a_task.await;
        });
    });
    let (redirect_port, _) = ports_rx.recv().expect("ports");
    let mirror = dir.path().join("redirect-mirror.git");
    let res = fetch_commits(
        &mirror,
        &format!("http://127.0.0.1:{redirect_port}/acme/shop.git"),
        Some(("x-access-token", CANARY_TOKEN)),
        &["1111111111111111111111111111111111111111"],
        Duration::from_secs(10),
    );
    let _ = stop_tx.send(());
    let _ = server_thread.join();

    assert!(res.is_err(), "redirected git fetch must fail");
    let err_msg = res.expect_err("err").to_string();
    assert!(
        !err_msg.contains(CANARY_TOKEN),
        "error message leaked token: {err_msg}"
    );
    assert_eq!(
        attacker_hits.load(Ordering::SeqCst),
        0,
        "git fetch followed redirect to cross-origin server"
    );
    assert!(attacker_auth.lock().expect("lock").is_empty());
}

fn verify_partial_clone_is_not_linked_as_alternate(
    workspace: &Path,
    fixture: &RepoFixture,
    base_url: &str,
    port: u16,
    path_env: &str,
) {
    git_cmd(
        &fixture.bare_repo,
        &["config", "uploadpack.allowfilter", "true"],
    );
    let partial_clone = workspace.join("partial-clone");
    let bare_file_url = format!("file://{}", fixture.bare_repo.display());
    git_cmd(
        workspace,
        &[
            "clone",
            "-q",
            "--no-checkout",
            "--filter=blob:none",
            &bare_file_url,
            partial_clone.to_str().expect("utf-8"),
        ],
    );
    git_cmd(
        &partial_clone,
        &[
            "remote",
            "set-url",
            "origin",
            &format!("{base_url}/acme/shop.git"),
        ],
    );

    let partial_home = workspace.join("partial-home");
    let pr7_url = format!("{base_url}/acme/shop/pull/7");
    let out = run_sych(
        &partial_clone,
        &partial_home,
        &["review", &pr7_url, "--models", "fake", "--semantic", "off"],
        path_env,
        "error",
        &[],
    );
    assert!(
        out.status.success(),
        "review inside partial/promisor clone failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mirror = partial_home
        .join("xdg-data/sych/mirrors")
        .join(format!("127.0.0.1_{port}"))
        .join("acme__shop.git");
    assert!(
        !mirror.join("objects/info/alternates").exists(),
        "partial/promisor clone must never be linked into mirror alternates"
    );
}

fn verify_active_alternate_prunes_gc_sych_refs(
    temp_clone: &Path,
    shared_home: &Path,
    mirror: &Path,
    pr8_url: &str,
    path_env: &str,
) {
    let vanished_packed = "3333333333333333333333333333333333333333";
    let vanished_loose = "4444444444444444444444444444444444444444";
    fs::write(
        mirror.join("packed-refs"),
        format!("{vanished_packed} refs/sych/{vanished_packed}\n"),
    )
    .expect("write packed-refs");
    fs::write(
        mirror.join("refs/sych").join(vanished_loose),
        format!("{vanished_loose}\n"),
    )
    .expect("write loose ref");

    let active_gc_run = run_sych(
        temp_clone,
        shared_home,
        &["review", pr8_url, "--models", "fake", "--semantic", "off"],
        path_env,
        "error",
        &[],
    );
    assert!(
        active_gc_run.status.success(),
        "review with active alternate after lending-clone gc failed: {}",
        String::from_utf8_lossy(&active_gc_run.stderr)
    );
    assert!(!mirror.join("refs/sych").join(vanished_loose).exists());
    assert!(
        !fs::read_to_string(mirror.join("packed-refs"))
            .unwrap_or_default()
            .contains(vanished_packed)
    );
}

fn verify_deleted_lending_clone_prunes_dangling_sych_refs(
    workspace: &Path,
    fixture: &RepoFixture,
    base_url: &str,
    port: u16,
    path_env: &str,
) {
    let temp_clone = workspace.join("ephemeral-clone");
    fs::create_dir_all(&temp_clone).expect("mkdir ephemeral-clone");
    git_cmd(&temp_clone, &["init", "-q", "-b", "main"]);
    git_cmd(
        &temp_clone,
        &[
            "remote",
            "add",
            "origin",
            &format!("{base_url}/acme/shop.git"),
        ],
    );
    git_cmd(
        &temp_clone,
        &[
            "fetch",
            "-q",
            fixture.bare_repo.to_str().expect("utf-8"),
            "refs/heads/main:refs/remotes/origin/main",
        ],
    );

    let shared_home = workspace.join("vanished-alt-home");
    let pr8_url = format!("{base_url}/acme/shop/pull/8");
    let first = run_sych(
        &temp_clone,
        &shared_home,
        &["review", &pr8_url, "--models", "fake", "--semantic", "off"],
        path_env,
        "error",
        &[],
    );
    assert!(
        first.status.success(),
        "initial review in lending clone failed: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    let mirror = shared_home
        .join("xdg-data/sych/mirrors")
        .join(format!("127.0.0.1_{port}"))
        .join("acme__shop.git");
    assert!(mirror.join("objects/info/alternates").is_file());

    verify_active_alternate_prunes_gc_sych_refs(
        &temp_clone,
        &shared_home,
        &mirror,
        &pr8_url,
        path_env,
    );

    // Pack existing `refs/sych/*` refs in `mirror` and add an unrelated broken loose ref, then
    // delete the lending clone completely so `refs/sych/<base_sha>` is a packed ref with a missing
    // tip object.
    git_cmd(&mirror, &["pack-refs", "--all"]);
    let unrelated_loose = "5555555555555555555555555555555555555555";
    fs::create_dir_all(mirror.join("refs/sych")).expect("mkdir refs/sych");
    fs::write(
        mirror.join("refs/sych").join(unrelated_loose),
        format!("{unrelated_loose}\n"),
    )
    .expect("write unrelated loose ref");
    fs::remove_dir_all(&temp_clone).expect("remove lending clone");
    let outside = workspace.join("outside");
    fs::create_dir_all(&outside).expect("mkdir outside");

    // Reviewing PR #7 (and PR #8 again) must prune the vanished alternate and broken `refs/sych/*`
    // refs, re-fetch missing objects cleanly, and succeed.
    for pr_num in [7_u64, 8_u64] {
        let url = format!("{base_url}/acme/shop/pull/{pr_num}");
        let second = run_sych(
            &outside,
            &shared_home,
            &["review", &url, "--models", "fake", "--semantic", "off"],
            path_env,
            "error",
            &[],
        );
        assert!(
            second.status.success(),
            "review of PR #{pr_num} after deleting lending clone failed: {}",
            String::from_utf8_lossy(&second.stderr)
        );
    }
    assert!(!mirror.join("objects/info/alternates").exists());
    assert!(!mirror.join("refs/sych").join(unrelated_loose).exists());
}

fn verify_sych_ask_with_config_resolves_remote_mirror(
    workspace: &Path,
    base_url: &str,
    port: u16,
    path_env: &str,
) {
    let outside = workspace.join("ask-outside-git");
    fs::create_dir_all(&outside).expect("mkdir ask-outside-git");
    let empty_xdg = workspace.join("ask-empty-xdg");
    let cfg_dir = workspace.join("ask-cfg");
    fs::create_dir_all(&cfg_dir).expect("mkdir ask-cfg");
    let cfg_path = write_personal_config(&cfg_dir, port, false);
    let cfg_str = cfg_path.to_str().expect("utf-8");

    let pr7_url = format!("{base_url}/acme/shop/pull/7");
    let rev_out = run_sych(
        &outside,
        &empty_xdg,
        &[
            "review",
            &pr7_url,
            "--config",
            cfg_str,
            "--models",
            "local",
            "--semantic",
            "off",
        ],
        path_env,
        "error",
        &[],
    );
    assert!(
        rev_out.status.success(),
        "review failed: {}",
        String::from_utf8_lossy(&rev_out.stderr)
    );
    let rev_json: Value = serde_json::from_slice(&rev_out.stdout).expect("review json");
    let run_id = rev_json["review_result"]["run_id"]
        .as_str()
        .expect("run_id");

    let tour_out = run_sych(
        &outside,
        &empty_xdg,
        &[
            "tour", "--run", run_id, "--config", cfg_str, "--models", "local",
        ],
        path_env,
        "error",
        &[],
    );
    assert!(
        tour_out.status.success(),
        "sych tour failed: {}",
        String::from_utf8_lossy(&tour_out.stderr)
    );
    let tour_json: Value = serde_json::from_slice(&tour_out.stdout).expect("tour json");
    let step_id = tour_json["tour"]["steps"][0]["id"]
        .as_str()
        .expect("step_id");

    let ask_out = run_sych(
        &outside,
        &empty_xdg,
        &[
            "ask",
            "--run",
            run_id,
            "--step",
            step_id,
            "--question",
            "Why can the order event be lost?",
            "--config",
            cfg_str,
            "--models",
            "local",
        ],
        path_env,
        "error",
        &[],
    );
    assert!(
        ask_out.status.success(),
        "sych ask --config failed on remote GitHub mirror: {}",
        String::from_utf8_lossy(&ask_out.stderr)
    );
    let ask_json: Value = serde_json::from_slice(&ask_out.stdout).expect("ask json");
    assert_eq!(ask_json["reply"]["type"], "EXPLANATION");
}

#[cfg(unix)]
#[test]
fn partial_clones_vanished_alternates_and_sych_ask_with_config_work_end_to_end() {
    let fixture = create_repo_fixture();
    let state: SharedState = Arc::new(Mutex::new(MockState {
        git_root: fixture_git_root(&fixture),
        expected_token: Some(CANARY_TOKEN.into()),
        default_branch: "main".into(),
        ..MockState::default()
    }));
    {
        let mut s = state.lock().expect("mock lock");
        s.pulls.insert(
            7,
            json!({
                "number": 7,
                "state": "open",
                "merged": false,
                "title": "PR 7",
                "body": "Ensure Save publishes order-created atomically.",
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
                "title": "PR 8",
                "body": "Second head.",
                "head": { "sha": fixture.second_head_sha, "ref": "pr-8-branch", "repo": { "full_name": "acme/shop" } },
                "base": { "sha": fixture.base_sha, "ref": "main", "repo": { "full_name": "acme/shop" } }
            }),
        );
    }

    let server = spawn_mock_server(&state);
    let workspace = TempDir::new().expect("workspace");
    let (_, path_env) = install_fake_gh(workspace.path(), Some(CANARY_TOKEN));

    verify_partial_clone_is_not_linked_as_alternate(
        workspace.path(),
        &fixture,
        &server.base_url,
        server.port,
        &path_env,
    );
    verify_deleted_lending_clone_prunes_dangling_sych_refs(
        workspace.path(),
        &fixture,
        &server.base_url,
        server.port,
        &path_env,
    );
    verify_sych_ask_with_config_resolves_remote_mirror(
        workspace.path(),
        &server.base_url,
        server.port,
        &path_env,
    );
}
