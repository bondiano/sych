//! Mock GitHub REST API, GitLab REST v4 API, Git Smart HTTP (`git http-backend`) and `OpenRouter`
//! SSE model server.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::runtime::Builder;
use tokio::sync::oneshot;

#[path = "gitlab_api.rs"]
mod gitlab_api;

pub const CANARY_TOKEN: &str = "ghp_CanarySecretToken214XYZ9876543210";
pub const INLINE_BODY_SECRET: &str = "sk-live-InlineBodySecret9999999999999999";

#[derive(Default)]
pub struct MockState {
    pub git_root: PathBuf,
    pub expected_token: Option<String>,
    pub pulls: BTreeMap<u64, Value>,
    pub merge_requests: BTreeMap<u64, Value>,
    /// GitLab MR pipelines by MR IID, and jobs by pipeline ID.
    pub gitlab_mr_pipelines: BTreeMap<u64, Vec<Value>>,
    pub gitlab_pipeline_jobs: BTreeMap<u64, Vec<Value>>,
    /// HTTP Basic user git fetches authenticate as; `x-access-token` when unset.
    pub git_user: Option<String>,
    pub branches: BTreeMap<String, String>,
    pub default_branch: String,
    pub compares: BTreeMap<String, Value>,
    pub rest_requests: Vec<String>,
    pub info_refs_requests: usize,
    pub upload_pack_posts: usize,
    pub upload_pack_bodies: Vec<String>,
    pub model_prompts: Vec<(String, String, String)>,
    pub discovery_calls: usize,
}

pub type SharedState = Arc<Mutex<MockState>>;

fn check_bearer(headers: &HeaderMap, expected: Option<&str>) -> bool {
    let actual = headers.get("authorization").and_then(|v| v.to_str().ok());
    match expected {
        Some(tok) => actual == Some(&format!("Bearer {tok}")),
        None => actual.is_none(),
    }
}

pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(TABLE[((triple >> 18) & 0x3f) as usize]));
        out.push(char::from(TABLE[((triple >> 12) & 0x3f) as usize]));
        if chunk.len() > 1 {
            out.push(char::from(TABLE[((triple >> 6) & 0x3f) as usize]));
        } else {
            out.push('=');
        }

        if chunk.len() > 2 {
            out.push(char::from(TABLE[(triple & 0x3f) as usize]));
        } else {
            out.push('=');
        }
    }
    out
}

fn check_git_basic(headers: &HeaderMap, user: Option<&str>, expected: Option<&str>) -> bool {
    let actual = headers.get("authorization").and_then(|v| v.to_str().ok());
    match expected {
        Some(tok) => {
            let user = user.unwrap_or("x-access-token");
            let encoded = base64_encode(format!("{user}:{tok}").as_bytes());
            actual == Some(&format!("Basic {encoded}"))
        }
        None => actual.is_none(),
    }
}

async fn api_repo(
    State(state): State<SharedState>,
    AxumPath((owner, repo)): AxumPath<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let mut s = state.lock().expect("mock lock");
    s.rest_requests.push(format!("GET /repos/{owner}/{repo}"));
    if !check_bearer(&headers, s.expected_token.as_deref()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        )
            .into_response();
    }

    Json(json!({
        "id": 101,
        "full_name": format!("{owner}/{repo}"),
        "default_branch": s.default_branch,
    }))
    .into_response()
}

async fn api_pull(
    State(state): State<SharedState>,
    AxumPath((owner, repo, number)): AxumPath<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    let mut s = state.lock().expect("mock lock");
    s.rest_requests
        .push(format!("GET /repos/{owner}/{repo}/pulls/{number}"));
    if !check_bearer(&headers, s.expected_token.as_deref()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        )
            .into_response();
    }

    match s.pulls.get(&number) {
        Some(pr) => Json(pr.clone()).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "message": "Not Found" })),
        )
            .into_response(),
    }
}

async fn api_branch(
    State(state): State<SharedState>,
    AxumPath((owner, repo, branch)): AxumPath<(String, String, String)>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let mut s = state.lock().expect("mock lock");
    s.rest_requests.push(format!("GET {}", uri.path()));
    if !check_bearer(&headers, s.expected_token.as_deref()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        )
            .into_response();
    }

    match s.branches.get(&branch) {
        Some(sha) => Json(json!({
            "name": branch,
            "commit": { "sha": sha },
            "repo": format!("{owner}/{repo}"),
        }))
        .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "message": "Branch not found" })),
        )
            .into_response(),
    }
}

async fn api_compare(
    State(state): State<SharedState>,
    AxumPath((owner, repo, spec)): AxumPath<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let mut s = state.lock().expect("mock lock");
    s.rest_requests
        .push(format!("GET /repos/{owner}/{repo}/compare/{spec}"));
    if !check_bearer(&headers, s.expected_token.as_deref()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        )
            .into_response();
    }

    match s.compares.get(&spec) {
        Some(cmp) => Json(cmp.clone()).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "message": "Not Found" })),
        )
            .into_response(),
    }
}

async fn api_branches_where_head(
    State(state): State<SharedState>,
    AxumPath((owner, repo, sha)): AxumPath<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let mut s = state.lock().expect("mock lock");
    s.rest_requests.push(format!(
        "GET /repos/{owner}/{repo}/commits/{sha}/branches-where-head"
    ));
    if !check_bearer(&headers, s.expected_token.as_deref()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        )
            .into_response();
    }

    let matches: Vec<Value> = s
        .branches
        .iter()
        .filter(|(_, b_sha)| b_sha.eq_ignore_ascii_case(&sha))
        .map(|(name, b_sha)| json!({ "name": name, "commit": { "sha": b_sha } }))
        .collect();
    Json(matches).into_response()
}

fn parse_cgi_response(raw: &[u8]) -> Response {
    let (header_bytes, body) = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|pos| (&raw[..pos], &raw[pos + 4..]))
        .or_else(|| {
            raw.windows(2)
                .position(|w| w == b"\n\n")
                .map(|pos| (&raw[..pos], &raw[pos + 2..]))
        })
        .expect("CGI header separator from git http-backend");

    let header_str = String::from_utf8_lossy(header_bytes);
    let mut status = StatusCode::OK;
    let mut headers = HeaderMap::new();
    for line in header_str.lines() {
        let line = line.trim_end_matches('\r');
        let Some((name, val)) = line.split_once(':') else {
            continue;
        };
        let val = val.trim();
        if name.eq_ignore_ascii_case("status") {
            if let Some(code_str) = val.split_whitespace().next()
                && let Ok(code) = code_str.parse::<u16>()
                && let Ok(parsed) = StatusCode::from_u16(code)
            {
                status = parsed;
            }
        } else if let (Ok(hname), Ok(hval)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(val),
        ) {
            headers.insert(hname, hval);
        }
    }

    (status, headers, body.to_vec()).into_response()
}

async fn git_smart_http(
    State(state): State<SharedState>,
    AxumPath((owner, repo_dot_git, git_tail)): AxumPath<(String, String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let git_root = {
        let mut s = state.lock().expect("mock lock");
        if !check_git_basic(&headers, s.git_user.as_deref(), s.expected_token.as_deref()) {
            return (
                StatusCode::UNAUTHORIZED,
                [("www-authenticate", "Basic realm=\"GitHub\"")],
                "Authentication required\n",
            )
                .into_response();
        }

        if git_tail == "info/refs" {
            s.info_refs_requests += 1;
        } else if git_tail == "git-upload-pack" && method == Method::POST {
            s.upload_pack_posts += 1;
            s.upload_pack_bodies
                .push(String::from_utf8_lossy(&body).into_owned());
        }

        s.git_root.clone()
    };

    let path_info = format!("/{owner}/{repo_dot_git}/{git_tail}");
    let query = uri.query().unwrap_or_default();
    let mut cmd = Command::new("git");
    cmd.arg("http-backend")
        .env("GIT_PROJECT_ROOT", &git_root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REQUEST_METHOD", method.as_str())
        .env("PATH_INFO", &path_info)
        .env("QUERY_STRING", query)
        .env("REMOTE_ADDR", "127.0.0.1")
        .env("REMOTE_USER", "sych-test")
        .env("CONTENT_LENGTH", body.len().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(ct) = headers.get("content-type").and_then(|v| v.to_str().ok()) {
        cmd.env("CONTENT_TYPE", ct);
    }

    if let Some(proto) = headers.get("git-protocol").and_then(|v| v.to_str().ok()) {
        cmd.env("HTTP_GIT_PROTOCOL", proto);
    }

    let mut child = cmd.spawn().expect("spawn git http-backend");
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&body);
    }

    let out = child.wait_with_output().expect("wait git http-backend");
    assert!(
        out.status.success(),
        "git http-backend failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    parse_cgi_response(&out.stdout)
}

fn head_span_from_prompt(body: &Value) -> (String, u32, u32) {
    let messages = body["messages"].as_array().expect("messages");
    let user = messages
        .iter()
        .find(|m| m["role"] == "user")
        .and_then(|m| m["content"].as_str())
        .expect("user prompt");
    user.lines()
        .filter_map(|line| line.strip_prefix("<<<DATA "))
        .find_map(|line| {
            let mut words = line.split(' ').skip(1);
            let (id, side, place) = (words.next()?, words.next()?, words.next()?);
            let range = place.rsplit_once(':')?.1;
            let (start_s, end_s) = range.split_once('-').unwrap_or((range, range));
            let start: u32 = start_s.parse().ok()?;
            let end: u32 = end_s.parse().ok()?;
            (id.starts_with("ref-") && side == "HEAD").then(|| (id.to_owned(), start, end))
        })
        .expect("HEAD data span")
}

fn mock_verdict(body: &Value) -> Value {
    let (ref_id, start, end) = head_span_from_prompt(body);
    let anchor = json!({ "ref_id": ref_id, "start_line": 4.max(start), "end_line": 5.min(end) });
    json!({
        "verdicts": [{
            "candidate_id": "cand-1",
            "verdict": "CONFIRMED",
            "category": "DEFECT",
            "severity": "MEDIUM",
            "support": "SEMANTIC_ARGUMENT",
            "title": "Detached goroutine drops transactional event",
            "explanation": "Save launches publish asynchronously instead of returning tx(o).",
            "anchors": [anchor],
            "evidence_ids": [],
            "alternatives_checked": ["checked Save body"],
            "suggested_action": "Call tx(o) synchronously and return its error.",
            "validation_expectation": "Save returns tx(o) directly.",
            "limitations": [],
            "suggested_change": {
                "anchor": anchor,
                "replacement": "\treturn tx(o)"
            },
            "unverified_external_assumptions": []
        }],
        "context_requests": []
    })
}

fn mock_assessment(body: &Value) -> Value {
    let (ref_id, start, _) = head_span_from_prompt(body);
    let anchor = json!([{ "ref_id": ref_id, "start_line": start, "end_line": start }]);
    json!({
        "obligation_id": "ob-1",
        "applicability": "APPLIES",
        "proposed_status": "SUPPORTED",
        "criterion_results": [
            { "criterion_id": "c-1", "status": "MET", "anchors": anchor, "evidence_ids": [] }
        ],
        "evidence_ids": [],
        "rationale": "Checked.",
        "limitations": [],
        "missing_inputs": [],
        "not_applicable_basis": null
    })
}

fn mock_tour(user: &str) -> Value {
    let steps: Vec<Value> = user
        .lines()
        .filter_map(|line| line.strip_prefix("- stop-"))
        .filter_map(|rest| rest.split_once(':'))
        .map(|(num, _)| {
            json!({
                "stop_id": format!("stop-{num}"),
                "title": "Detached goroutine in Save",
                "purpose": "Inspect the transaction boundary",
                "explanation": "Save launches publish asynchronously instead of returning tx(o).",
                "question": null,
                "example_snippets": []
            })
        })
        .collect();
    json!({
        "intent": "Review order publishing",
        "steps": steps,
    })
}

async fn mock_completions(
    State(state): State<SharedState>,
    Json(body): Json<Value>,
) -> ([(HeaderName, &'static str); 1], String) {
    let schema = body["response_format"]["json_schema"]["name"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let messages = body["messages"].as_array().expect("messages");
    let system = messages
        .iter()
        .find(|m| m["role"] == "system")
        .and_then(|m| m["content"].as_str())
        .unwrap_or_default()
        .to_owned();
    let user = messages
        .iter()
        .find(|m| m["role"] == "user")
        .and_then(|m| m["content"].as_str())
        .unwrap_or_default()
        .to_owned();

    let call_index = {
        let mut s = state.lock().expect("mock lock");
        s.model_prompts
            .push((schema.clone(), system.clone(), user.clone()));
        let is_audit = system.contains("risk auditor");
        if matches!(schema.as_str(), "review" | "discovery") && !is_audit {
            let idx = s.discovery_calls;
            s.discovery_calls += 1;
            Some(idx)
        } else {
            None
        }
    };

    let content = match schema.as_str() {
        "candidate_verdicts" => mock_verdict(&body),
        "obligation_assessment" => mock_assessment(&body),
        "tour" => mock_tour(&user),
        "followup" => json!({
            "answer": "Save launches publish(o) in a detached goroutine outside tx(o).",
            "anchors": [],
            "hypotheses": [],
            "context_requests": []
        }),
        _ => {
            let candidates = if call_index == Some(0) {
                let (ref_id, start, end) = head_span_from_prompt(&body);
                let anchor =
                    json!({ "ref_id": ref_id, "start_line": 4.max(start), "end_line": 5.min(end) });
                json!([{
                    "category": "DEFECT",
                    "claim": "Save drops transactional publish",
                    "conditions": ["whenever Save runs"],
                    "causal_chain": ["publish runs in a detached goroutine"],
                    "consequence": "order event can be lost",
                    "anchors": [anchor],
                    "evidence_ids": [],
                    "obligation_ids": [],
                    "preference_ids": [],
                    "proposed_severity": "MEDIUM",
                    "disproof_question": "Does Save still call tx(o)?"
                }])
            } else {
                json!([])
            };
            let mut reply = json!({
                "candidates": candidates,
                "context_requests": [],
                "unresolved_questions": []
            });
            if schema == "review" {
                reply["assessments"] = json!([]);
            }

            reply
        }
    };

    let chunk = json!({
        "id": "gen-gh-test-1",
        "model": "fixture/test-model",
        "provider": "Fixture",
        "choices": [{
            "finish_reason": "stop",
            "delta": { "content": content.to_string() }
        }],
        "usage": { "prompt_tokens": 120, "completion_tokens": 60, "cost": 0.0001 }
    });
    (
        [(CONTENT_TYPE, "text/event-stream")],
        format!("data: {chunk}\n\ndata: [DONE]\n\n"),
    )
}

pub struct MockServer {
    pub port: u16,
    pub base_url: String,
    stop_tx: Option<oneshot::Sender<()>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }

        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub fn spawn_mock_server(state: &SharedState) -> MockServer {
    let (addr_tx, addr_rx) = mpsc::channel();
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let server_state = Arc::clone(state);
    let handle = thread::spawn(move || {
        let rt = Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let port = listener.local_addr().expect("addr").port();
            addr_tx.send(port).expect("send port");
            let app = Router::new()
                .route("/api/v3/repos/{owner}/{repo}", get(api_repo))
                .route("/api/v3/repos/{owner}/{repo}/pulls/{number}", get(api_pull))
                .route(
                    "/api/v3/repos/{owner}/{repo}/branches/{branch}",
                    get(api_branch),
                )
                .route(
                    "/api/v3/repos/{owner}/{repo}/commits/{sha}/branches-where-head",
                    get(api_branches_where_head),
                )
                .route(
                    "/api/v3/repos/{owner}/{repo}/compare/{spec}",
                    get(api_compare),
                )
                .route("/{owner}/{repo_dot_git}/{*git_tail}", any(git_smart_http))
                .route("/chat/completions", post(mock_completions))
                .merge(gitlab_api::routes())
                .with_state(server_state);
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = stop_rx.await;
                })
                .await
                .expect("serve");
        });
    });
    let port = addr_rx.recv().expect("port");
    MockServer {
        port,
        base_url: format!("http://127.0.0.1:{port}"),
        stop_tx: Some(stop_tx),
        handle: Some(handle),
    }
}
