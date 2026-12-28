//! Mock GitHub REST API and workspace/CLI helpers for `cli_learn_human` integration tests.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use axum::Json;
use axum::Router;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::runtime::Builder;
use tokio::sync::oneshot;

pub const CANARY_SECRET: &str = "ghp_0123456789abcdefABCDEF";

pub type ForcedResponse = (StatusCode, Vec<(&'static str, &'static str)>, Value);

#[derive(Default)]
pub struct GithubFixture {
    pub pulls: Vec<Value>,
    pub comments: BTreeMap<u64, Vec<Value>>,
    pub files: BTreeMap<u64, Vec<Value>>,
    pub forced_status: Option<ForcedResponse>,
    pub requests: Vec<(String, String)>,
}

pub type SharedGithub = Arc<Mutex<GithubFixture>>;

#[derive(Deserialize)]
struct PageQuery {
    #[serde(default = "default_per_page")]
    per_page: usize,
    #[serde(default = "default_page")]
    page: usize,
}

const fn default_per_page() -> usize {
    100
}

const fn default_page() -> usize {
    1
}

fn slice_page(items: &[Value], page: usize, per_page: usize) -> (Vec<Value>, bool) {
    let start = page.saturating_sub(1).saturating_mul(per_page);
    if start >= items.len() {
        return (Vec::new(), false);
    }

    let end = (start + per_page).min(items.len());
    (items[start..end].to_vec(), end < items.len())
}

async fn handle_pulls(
    State(state): State<SharedGithub>,
    method: Method,
    AxumPath((owner, repo)): AxumPath<(String, String)>,
    Query(q): Query<PageQuery>,
) -> Response {
    let mut s = state.lock().expect("fixture lock");
    s.requests.push((
        method.to_string(),
        format!("/repos/{owner}/{repo}/pulls?page={}", q.page),
    ));
    if method != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }

    if let Some((status, headers, body)) = &s.forced_status {
        let mut hmap = HeaderMap::new();
        for (k, v) in headers {
            hmap.insert(*k, (*v).parse().expect("header"));
        }
        return (*status, hmap, Json(body.clone())).into_response();
    }

    let (page_items, has_next) = slice_page(&s.pulls, q.page, q.per_page);
    let mut hmap = HeaderMap::new();
    if has_next {
        let link = format!(
            "<http://127.0.0.1/api/v3/repos/{owner}/{repo}/pulls?page={}>; rel=\"next\"",
            q.page + 1
        );
        hmap.insert("link", link.parse().expect("link"));
    }

    (StatusCode::OK, hmap, Json(page_items)).into_response()
}

async fn handle_comments(
    State(state): State<SharedGithub>,
    method: Method,
    AxumPath((owner, repo, number)): AxumPath<(String, String, u64)>,
    Query(q): Query<PageQuery>,
) -> Response {
    let mut s = state.lock().expect("fixture lock");
    s.requests.push((
        method.to_string(),
        format!(
            "/repos/{owner}/{repo}/pulls/{number}/comments?page={}",
            q.page
        ),
    ));
    if method != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }

    let all = s.comments.get(&number).cloned().unwrap_or_default();
    let (page_items, has_next) = slice_page(&all, q.page, q.per_page);
    let mut hmap = HeaderMap::new();
    if has_next {
        let link = format!(
            "<http://127.0.0.1/api/v3/repos/{owner}/{repo}/pulls/{number}/comments?page={}>; rel=\"next\"",
            q.page + 1
        );
        hmap.insert("link", link.parse().expect("link"));
    }

    (StatusCode::OK, hmap, Json(page_items)).into_response()
}

async fn handle_files(
    State(state): State<SharedGithub>,
    method: Method,
    AxumPath((owner, repo, number)): AxumPath<(String, String, u64)>,
    Query(q): Query<PageQuery>,
) -> Response {
    let mut s = state.lock().expect("fixture lock");
    s.requests.push((
        method.to_string(),
        format!("/repos/{owner}/{repo}/pulls/{number}/files?page={}", q.page),
    ));
    if method != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }

    let all = s.files.get(&number).cloned().unwrap_or_default();
    let (page_items, has_next) = slice_page(&all, q.page, q.per_page);
    let mut hmap = HeaderMap::new();
    if has_next {
        let link = format!(
            "<http://127.0.0.1/api/v3/repos/{owner}/{repo}/pulls/{number}/files?page={}>; rel=\"next\"",
            q.page + 1
        );
        hmap.insert("link", link.parse().expect("link"));
    }

    (StatusCode::OK, hmap, Json(page_items)).into_response()
}

pub struct MockGithub {
    pub repo_url: String,
    stop_tx: Option<oneshot::Sender<()>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for MockGithub {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }

        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub fn spawn_github(state: &SharedGithub) -> MockGithub {
    let (port_tx, port_rx) = mpsc::channel();
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let shared = Arc::clone(state);
    let handle = thread::spawn(move || {
        let rt = Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        rt.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let port = listener.local_addr().expect("addr").port();
            port_tx.send(port).expect("send port");
            let app = Router::new()
                .route("/api/v3/repos/{owner}/{repo}/pulls", any(handle_pulls))
                .route(
                    "/api/v3/repos/{owner}/{repo}/pulls/{number}/comments",
                    any(handle_comments),
                )
                .route(
                    "/api/v3/repos/{owner}/{repo}/pulls/{number}/files",
                    any(handle_files),
                )
                .with_state(shared);
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = stop_rx.await;
                })
                .await
                .expect("serve");
        });
    });
    let port = port_rx.recv().expect("port");
    MockGithub {
        repo_url: format!("http://127.0.0.1:{port}/acme/shop"),
        stop_tx: Some(stop_tx),
        handle: Some(handle),
    }
}

pub fn recent_iso(days_ago: i64) -> String {
    let ts = sych_core::Timestamp::from_second(
        sych_core::Timestamp::now().as_second() - days_ago * 86_400,
    )
    .expect("ts");
    ts.to_string()
}

pub fn pr_json(number: u64, author: &str, days_ago: i64) -> Value {
    let ts = recent_iso(days_ago);
    json!({
        "number": number,
        "state": "closed",
        "title": format!("PR #{number}"),
        "html_url": format!("https://github.com/acme/shop/pull/{number}"),
        "user": { "login": author },
        "updated_at": ts,
        "closed_at": ts
    })
}

pub fn comment_json(
    id: u64,
    pr: u64,
    author: &str,
    user_type: &str,
    path: &str,
    body: &str,
) -> Value {
    json!({
        "id": id,
        "path": path,
        "body": body,
        "html_url": format!("https://github.com/acme/shop/pull/{pr}#discussion_r{id}"),
        "user": { "login": author, "type": user_type },
        "created_at": recent_iso(1)
    })
}

pub fn setup_workspace(endpoint: Option<&str>, budget_override: Option<&str>) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    fs::create_dir_all(dir.path().join("repo")).expect("repo");
    if let Some(ep) = endpoint {
        fs::write(
            dir.path().join("prices.json"),
            r#"{"schema_version":1,"revision":"test","prices":{"deepseek/deepseek-v4.1-flash":{"input_per_mtok":300000,"output_per_mtok":1200000}}}"#,
        )
        .expect("prices");
        let budget_block = budget_override.unwrap_or_default();
        fs::write(
            dir.path().join("sych.yaml"),
            format!(
                "schema_version: 1
mode: personal
models:
  providers:
    openrouter:
      adapter: openrouter
      endpoint: \"{ep}\"
      api_key_env: CARGO_PKG_NAME
      allowed_modes: [personal_local]
  profiles:
    cheap_api:
      provider: openrouter
      model: deepseek/deepseek-v4.1-flash
      billing_kind: api_usage
      enforcement: api_hard
      upstreams: [deepseek]
  roles:
    reviewer: cheap_api
  price_catalog_file: prices.json
{budget_block}"
            ),
        )
        .expect("config");
    }

    dir
}

pub fn run_sych(dir: &Path, with_config: bool, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sych"));
    cmd.current_dir(dir)
        .env("XDG_CONFIG_HOME", dir.join("user-config"))
        .env("XDG_DATA_HOME", dir.join("user-data"))
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_HOST")
        .args(args)
        .args(["--repo", "repo"]);
    if with_config {
        cmd.args(["--config", "sych.yaml"]);
    }

    cmd.output().expect("sych")
}

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}
