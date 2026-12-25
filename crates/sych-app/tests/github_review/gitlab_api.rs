//! Mock GitLab REST v4 API: projects, merge requests, branches, commits and the refs that hold
//! a commit, behind the same bearer check as the GitHub mock.

use axum::Json;
use axum::Router;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde_json::{Value, json};

use super::{MockState, SharedState, check_bearer};

fn deny_unauthorized(s: &mut MockState, uri: &Uri, headers: &HeaderMap) -> Option<Response> {
    s.rest_requests.push(format!("GET {}", uri.path()));
    (!check_bearer(headers, s.expected_token.as_deref())).then(|| {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "401 Unauthorized" })),
        )
            .into_response()
    })
}

fn gitlab_not_found(what: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "message": format!("404 {what} Not Found") })),
    )
        .into_response()
}

async fn gl_project(
    State(state): State<SharedState>,
    AxumPath(path): AxumPath<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let mut s = state.lock().expect("mock lock");
    if let Some(denied) = deny_unauthorized(&mut s, &uri, &headers) {
        return denied;
    }

    Json(json!({
        "id": 101,
        "path_with_namespace": path,
        "default_branch": s.default_branch,
    }))
    .into_response()
}

async fn gl_merge_request(
    State(state): State<SharedState>,
    AxumPath((_, iid)): AxumPath<(u64, u64)>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let mut s = state.lock().expect("mock lock");
    if let Some(denied) = deny_unauthorized(&mut s, &uri, &headers) {
        return denied;
    }

    s.merge_requests.get(&iid).map_or_else(
        || gitlab_not_found("Merge Request"),
        |mr| Json(mr.clone()).into_response(),
    )
}

async fn gl_branch(
    State(state): State<SharedState>,
    AxumPath((_, branch)): AxumPath<(u64, String)>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let mut s = state.lock().expect("mock lock");
    if let Some(denied) = deny_unauthorized(&mut s, &uri, &headers) {
        return denied;
    }

    s.branches.get(&branch).map_or_else(
        || gitlab_not_found("Branch"),
        |sha| Json(json!({ "name": branch, "commit": { "id": sha } })).into_response(),
    )
}

/// A branch name or any full commit id, as a fork network's shared objects make every commit of
/// a fork readable through the parent project.
async fn gl_commit(
    State(state): State<SharedState>,
    AxumPath((_, reference)): AxumPath<(u64, String)>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let mut s = state.lock().expect("mock lock");
    if let Some(denied) = deny_unauthorized(&mut s, &uri, &headers) {
        return denied;
    }

    let sha = s.branches.get(&reference).cloned().or_else(|| {
        (reference.len() == 40 && reference.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| reference.clone())
    });
    sha.map_or_else(
        || gitlab_not_found("Commit"),
        |sha| Json(json!({ "id": sha })).into_response(),
    )
}

async fn gl_commit_refs(
    State(state): State<SharedState>,
    AxumPath((_, sha)): AxumPath<(u64, String)>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let mut s = state.lock().expect("mock lock");
    if let Some(denied) = deny_unauthorized(&mut s, &uri, &headers) {
        return denied;
    }

    let refs: Vec<Value> = s
        .branches
        .iter()
        .filter(|(_, b_sha)| b_sha.eq_ignore_ascii_case(&sha))
        .map(|(name, _)| json!({ "type": "branch", "name": name }))
        .collect();
    Json(refs).into_response()
}

async fn gl_mr_pipelines(
    State(state): State<SharedState>,
    AxumPath((_, iid)): AxumPath<(u64, u64)>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let mut s = state.lock().expect("mock lock");
    if let Some(denied) = deny_unauthorized(&mut s, &uri, &headers) {
        return denied;
    }

    let list = s.gitlab_mr_pipelines.get(&iid).cloned().unwrap_or_default();
    Json(list).into_response()
}

async fn gl_pipeline_jobs(
    State(state): State<SharedState>,
    AxumPath((_, pid)): AxumPath<(u64, u64)>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let mut s = state.lock().expect("mock lock");
    if let Some(denied) = deny_unauthorized(&mut s, &uri, &headers) {
        return denied;
    }

    let list = s
        .gitlab_pipeline_jobs
        .get(&pid)
        .cloned()
        .unwrap_or_default();
    Json(list).into_response()
}

pub fn routes() -> Router<SharedState> {
    Router::new()
        .route("/api/v4/projects/{path}", get(gl_project))
        .route(
            "/api/v4/projects/{id}/merge_requests/{iid}",
            get(gl_merge_request),
        )
        .route(
            "/api/v4/projects/{id}/merge_requests/{iid}/pipelines",
            get(gl_mr_pipelines),
        )
        .route(
            "/api/v4/projects/{id}/pipelines/{pid}/jobs",
            get(gl_pipeline_jobs),
        )
        .route(
            "/api/v4/projects/{id}/repository/branches/{branch}",
            get(gl_branch),
        )
        .route(
            "/api/v4/projects/{id}/repository/commits/{reference}",
            get(gl_commit),
        )
        .route(
            "/api/v4/projects/{id}/repository/commits/{sha}/refs",
            get(gl_commit_refs),
        )
}
