use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::fake_model;
use crate::support::{
    NOOP_EXEC_YAML, ROUTING_POLICY, commit, git, init_routed_repo, run_json, skipped_names,
    write_config, write_named_config,
};

fn serve_git_http(
    stream: &mut TcpStream,
    git_root: &Path,
    method: &str,
    path: &str,
    query: &str,
    req: &str,
    initial: &[u8],
) {
    let mut body = Vec::new();
    if let Some(idx) = initial.windows(4).position(|w| w == b"\r\n\r\n") {
        body.extend_from_slice(&initial[idx + 4..]);
        let content_len: usize = req[..idx]
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while body.len() < content_len {
            let mut more = [0u8; 4096];
            let Ok(m) = stream.read(&mut more) else {
                break;
            };
            if m == 0 {
                break;
            }

            body.extend_from_slice(&more[..m]);
        }
        body.truncate(content_len);
    }

    let content_type = req
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-type").then(|| v.trim())
        })
        .unwrap_or("");
    let mut child = Command::new("git")
        .arg("http-backend")
        .env("GIT_PROJECT_ROOT", git_root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REQUEST_METHOD", method)
        .env("PATH_INFO", path)
        .env("QUERY_STRING", query)
        .env("CONTENT_TYPE", content_type)
        .env("CONTENT_LENGTH", body.len().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("git http-backend");
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&body);
    }

    let raw = child.wait_with_output().expect("cgi output").stdout;
    let (hdrs, payload) = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map_or((&[][..], raw.as_slice()), |i| (&raw[..i], &raw[i + 4..]));
    let mut resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n",
        payload.len()
    )
    .into_bytes();
    for line in String::from_utf8_lossy(hdrs).lines() {
        if !line.to_ascii_lowercase().starts_with("status:") && !line.is_empty() {
            resp.extend_from_slice(line.as_bytes());
            resp.extend_from_slice(b"\r\n");
        }
    }
    resp.extend_from_slice(b"\r\n");
    resp.extend_from_slice(payload);
    let _ = stream.write_all(&resp);
}

fn spawn_scm_mock(
    git_root: PathBuf,
    routes: Arc<Mutex<Vec<(String, String)>>>,
) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let base_url = format!("http://127.0.0.1:{port}");
    let handle = thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 8192];
            let Ok(n) = stream.read(&mut buf) else {
                continue;
            };
            if n == 0 {
                continue;
            }

            let req = String::from_utf8_lossy(&buf[..n]);
            let parts: Vec<&str> = req
                .lines()
                .next()
                .unwrap_or("")
                .split_whitespace()
                .collect();
            if parts.len() < 2 {
                continue;
            }

            let (method, path_and_query) = (parts[0], parts[1]);
            let (path, query) = path_and_query
                .split_once('?')
                .unwrap_or((path_and_query, ""));
            if path.contains(".git/") {
                serve_git_http(&mut stream, &git_root, method, path, query, &req, &buf[..n]);
                continue;
            }

            let found = routes
                .lock()
                .expect("routes")
                .iter()
                .find(|(p, _)| p == path)
                .map(|(_, body)| body.clone());
            let (status, body) = found.map_or_else(
                || ("404 Not Found", r#"{"message":"not found"}"#.to_owned()),
                |b| ("200 OK", b),
            );
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    (base_url, handle)
}

fn seed_scm_mock_repo(dir: &Path) -> (PathBuf, String, String, String) {
    let git_root = dir.join("git-root");
    let bare = git_root.join("acme/shop.git");
    fs::create_dir_all(&bare).expect("bare");
    git(&bare, &["init", "-q", "--bare"]);

    let work = dir.join("work");
    fs::create_dir_all(&work).expect("work");
    git(&work, &["init", "-q", "-b", "main"]);
    let base_sha = commit(
        &work,
        &[
            (".sych/config.yaml", ROUTING_POLICY),
            ("src/lib.rs", "pub fn a() -> u32 { 1 }\n"),
        ],
        "base",
    );
    git(&work, &["branch", "develop"]);
    git(&work, &["checkout", "-qb", "feat/small", "develop"]);
    let small_head = commit(
        &work,
        &[("src/lib.rs", "pub fn a() -> u32 { 2 }\n")],
        "small",
    );

    git(&work, &["checkout", "-qb", "feat/mig", "develop"]);
    let mig_head = commit(
        &work,
        &[("migrations/001.sql", "CREATE TABLE orders (id INT);\n")],
        "mig",
    );
    git(
        &work,
        &[
            "push",
            "-q",
            bare.to_str().expect("bare"),
            "main",
            "develop",
            "feat/small",
            "feat/mig",
        ],
    );
    git(&bare, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
    (git_root, base_sha, small_head, mig_head)
}

#[test]
fn github_pr_routes_by_branch_and_falls_back_on_fork() {
    let dir = TempDir::new().expect("tempdir");
    let (git_root, base_sha, small_head, _) = seed_scm_mock_repo(dir.path());
    let routes = Arc::new(Mutex::new(vec![
        (
            "/api/v3/repos/acme/shop/pulls/1".to_owned(),
            json!({
                "number": 1, "state": "open", "merged": false, "title": "Small tweak", "body": "Low risk",
                "head": { "sha": small_head, "ref": "feat/small", "repo": { "full_name": "acme/shop" } },
                "base": { "sha": base_sha, "ref": "develop", "repo": { "full_name": "acme/shop" } }
            })
            .to_string(),
        ),
        (
            "/api/v3/repos/acme/shop/pulls/2".to_owned(),
            json!({
                "number": 2, "state": "open", "merged": false, "title": "External fork PR", "body": "Fork",
                "head": { "sha": small_head, "ref": "fork-patch", "repo": { "full_name": "contrib/shop" } },
                "base": { "sha": base_sha, "ref": "main", "repo": { "full_name": "acme/shop" } }
            })
            .to_string(),
        ),
    ]));
    let (base_url, _handle) = spawn_scm_mock(git_root, routes);
    let cwd = dir.path().join("outside");
    fs::create_dir_all(&cwd).expect("cwd");
    let model = fake_model::start();
    let cfg = write_config(
        dir.path(),
        &model.endpoint,
        3_000_000,
        10_000_000,
        NOOP_EXEC_YAML,
    );

    let review_url = |url: &str| {
        run_json(
            dir.path(),
            &cwd,
            &cfg,
            &[
                "review",
                url,
                "--models",
                "fake",
                "--semantic",
                "off",
                "--format",
                "json",
            ],
        )
    };
    let fast = review_url(&format!("{base_url}/acme/shop/pull/1"));
    assert_eq!(
        fast["review_result"]["routing"]["selected_mode"],
        "fast_static"
    );
    assert_eq!(fast["review_result"]["routing"]["target_branch"], "develop");

    let fork = review_url(&format!("{base_url}/acme/shop/pull/2"));
    assert_eq!(
        fork["review_result"]["routing"]["requested_mode"],
        "deep_verification"
    );
    assert_eq!(
        fork["review_result"]["routing"]["selected_mode"],
        "standard"
    );
    assert_eq!(
        fork["review_result"]["routing"]["verification_fallback"],
        true
    );
    assert_eq!(fork["review_result"]["coverage"], "PARTIAL");
    assert!(
        skipped_names(&fork["review_result"]["routing"]).contains(&"execution:noop".to_owned())
    );
}

#[test]
fn gitlab_mr_routes_with_escalation_and_fork_fallback() {
    let dir = TempDir::new().expect("tempdir");
    let (git_root, base_sha, small_head, mig_head) = seed_scm_mock_repo(dir.path());
    let routes = Arc::new(Mutex::new(vec![
        (
            "/api/v4/projects/acme%2Fshop".to_owned(),
            json!({ "id": 10, "path_with_namespace": "acme/shop", "default_branch": "main" })
                .to_string(),
        ),
        (
            "/api/v4/projects/10/merge_requests/5".to_owned(),
            json!({
                "iid": 5, "state": "opened", "title": "Add orders table", "description": "Migration MR",
                "source_project_id": 10, "target_project_id": 10,
                "source_branch": "feat/mig", "target_branch": "develop",
                "diff_refs": { "base_sha": base_sha, "start_sha": base_sha, "head_sha": mig_head }
            })
            .to_string(),
        ),
        (
            "/api/v4/projects/10/merge_requests/6".to_owned(),
            json!({
                "iid": 6, "state": "opened", "title": "Fork MR", "description": "From fork",
                "source_project_id": 99, "target_project_id": 10,
                "source_branch": "ext-fix", "target_branch": "main",
                "diff_refs": { "base_sha": base_sha, "start_sha": base_sha, "head_sha": small_head }
            })
            .to_string(),
        ),
    ]));
    let (base_url, _handle) = spawn_scm_mock(git_root, routes);
    let cwd = dir.path().join("outside");
    fs::create_dir_all(&cwd).expect("cwd");
    let model = fake_model::start();
    let cfg_exec = write_config(
        dir.path(),
        &model.endpoint,
        3_000_000,
        10_000_000,
        NOOP_EXEC_YAML,
    );
    let cfg_no_exec = write_named_config(
        dir.path(),
        "sych-no-exec.yaml",
        &model.endpoint,
        3_000_000,
        10_000_000,
        "",
    );

    let review_url = |cfg: &Path, url: &str| {
        run_json(
            dir.path(),
            &cwd,
            cfg,
            &[
                "review",
                url,
                "--models",
                "fake",
                "--semantic",
                "off",
                "--format",
                "json",
            ],
        )
    };
    let mig = review_url(
        &cfg_no_exec,
        &format!("{base_url}/acme/shop/-/merge_requests/5"),
    );
    let mig_routing = &mig["review_result"]["routing"];
    assert_eq!(mig_routing["requested_mode"], "deep_verification");
    assert_eq!(mig_routing["escalated"], true);
    assert_eq!(mig_routing["target_branch"], "develop");
    assert_eq!(mig_routing["head_branch"], "feat/mig");
    assert_eq!(mig_routing["verification_fallback"], true);

    let gitlab_fork = review_url(
        &cfg_exec,
        &format!("{base_url}/acme/shop/-/merge_requests/6"),
    );
    let fork_routing = &gitlab_fork["review_result"]["routing"];
    assert_eq!(fork_routing["requested_mode"], "deep_verification");
    assert_eq!(fork_routing["selected_mode"], "standard");
    assert_eq!(fork_routing["verification_fallback"], true);
    assert!(skipped_names(fork_routing).contains(&"execution:noop".to_owned()));
}

#[test]
fn origin_head_symbolic_ref_and_runtime_docker_failure_fallback() {
    let model = fake_model::start();
    let dir = TempDir::new().expect("tempdir");
    let origin = dir.path().join("origin.git");
    fs::create_dir_all(&origin).expect("origin");
    git(&origin, &["init", "-q", "--bare", "-b", "main"]);

    let seed = init_routed_repo(dir.path(), ROUTING_POLICY);
    git(
        &seed,
        &["push", "-q", origin.to_str().expect("origin"), "main"],
    );
    let clone = dir.path().join("clone");
    git(
        dir.path(),
        &[
            "clone",
            "-q",
            origin.to_str().expect("origin"),
            clone.to_str().expect("clone"),
        ],
    );
    git(&clone, &["checkout", "-qb", "feat/runtime-fallback"]);
    commit(
        &clone,
        &[("src/lib.rs", "pub fn a() -> u32 { 2 }\n")],
        "edit",
    );
    let cfg = write_config(
        dir.path(),
        &model.endpoint,
        3_000_000,
        10_000_000,
        NOOP_EXEC_YAML,
    );

    let out = Command::new(env!("CARGO_BIN_EXE_sych"))
        .current_dir(&clone)
        .env("XDG_CONFIG_HOME", dir.path().join("user-config"))
        .env("XDG_DATA_HOME", dir.path().join("user-data"))
        .env("DOCKER_HOST", "unix:///nonexistent-sych-docker.sock")
        .args([
            "review",
            "--models",
            "fake",
            "--semantic",
            "off",
            "--format",
            "json",
        ])
        .arg("--config")
        .arg(&cfg)
        .output()
        .expect("sych");
    assert!(
        out.status.success(),
        "sych failed ({:?}):\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).expect("valid json");
    assert_eq!(report["snapshot"]["target_ref"], "refs/remotes/origin/HEAD");
    let r = &report["review_result"]["routing"];
    assert_eq!(r["target_branch"], "main");
    assert_eq!(r["matched_branch_rule"], "main");
    assert_eq!(r["requested_mode"], "deep_verification");
    assert_eq!(r["selected_mode"], "standard");
    assert_eq!(r["verification_fallback"], true);
    assert_eq!(report["review_result"]["coverage"], "PARTIAL");
    assert!(skipped_names(r).contains(&"execution:noop".to_owned()));
    assert!(
        report["review_result"]["unresolved_questions"]
            .as_array()
            .expect("questions")
            .iter()
            .any(|q| q
                .as_str()
                .is_some_and(|s| s.contains("VERIFICATION_UNAVAILABLE")))
    );
}
