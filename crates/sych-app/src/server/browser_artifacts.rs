//! `GET /v1/runs/:id/runtime` and `GET /v1/runs/:id/browser-artifacts/:artifact_id`:
//! access-controlled, retention-bounded runtime comparisons, stability decisions, and
//! redacted browser check artifact downloads with strict sandbox response headers (`#371`).

use std::path::Path as FsPath;
use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use sych_core::api::{RunBrowserArtifact, RunRuntime};
use sych_core::config::ApiRole;
use sych_core::{RunFacts, RunId};

use super::App;
use super::api::{Caller, result_error, status, storage_error, visible_run};
use super::error::ApiError;

const BROWSER_ARTIFACT_PREFIX: &str = "browser_artifact/";

fn content_type_for(artifact_id: &str) -> &'static str {
    let ext = FsPath::new(artifact_id)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("json") => "application/json",
        Some("log" | "txt") => "text/plain; charset=utf-8",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

/// `GET /v1/runs/:id/runtime`: runtime comparisons, stability decisions, and browser artifact metadata.
pub async fn runtime(
    State(app): State<Arc<App>>,
    caller: Caller,
    Path(id): Path<String>,
) -> Result<Json<RunRuntime>, ApiError> {
    caller.need(ApiRole::Reader)?;
    let view = visible_run(&app, &caller, &id, ApiRole::Reader).await?;
    let run = RunId(
        view.run_id
            .parse()
            .map_err(|_| status(StatusCode::NOT_FOUND, "NOT_FOUND", "no such object"))?,
    );
    let tenant = &caller.tenant_id;
    let _result = app
        .storage
        .load_result(tenant, run)
        .await
        .map_err(result_error)?;
    let (facts_available, comparisons, decisions, deploy_context) = match app
        .storage
        .load_optional_artifact::<RunFacts>(tenant, run, "facts")
        .await
        .map_err(|e| storage_error(&e))?
    {
        Some(facts) => (
            true,
            facts.runtime_comparisons,
            facts.runtime_decisions,
            facts.deploy_context,
        ),
        None => (false, Vec::new(), Vec::new(), None),
    };
    let stored = app
        .storage
        .list_run_artifacts_with_prefix(tenant, run, BROWSER_ARTIFACT_PREFIX)
        .await
        .map_err(|e| storage_error(&e))?;
    let browser_artifacts = stored
        .into_iter()
        .filter_map(|entry| {
            let artifact_id = entry.role.strip_prefix(BROWSER_ARTIFACT_PREFIX)?.to_owned();
            let content_type = content_type_for(&artifact_id).to_owned();
            Some(RunBrowserArtifact {
                artifact_id,
                content_type,
                size_bytes: entry.size_bytes,
                sha256: entry.sha256,
                available: entry.available,
            })
        })
        .collect();
    Ok(Json(RunRuntime {
        run_id: view.run_id,
        facts_available,
        comparisons,
        decisions,
        browser_artifacts,
        deploy_context,
    }))
}

pub async fn get(
    State(app): State<Arc<App>>,
    caller: Caller,
    Path((id, artifact_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    caller.need(ApiRole::Reader)?;
    if artifact_id.is_empty()
        || artifact_id.len() > 128
        || artifact_id == "."
        || artifact_id == ".."
        || artifact_id.contains("..")
        || !artifact_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(status(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "artifact_id must be 1..=128 safe ASCII characters ([A-Za-z0-9._-])",
        ));
    }

    let view = visible_run(&app, &caller, &id, ApiRole::Reader).await?;
    let run = RunId(
        view.run_id
            .parse()
            .map_err(|_| status(StatusCode::NOT_FOUND, "NOT_FOUND", "no such object"))?,
    );
    let role = format!("{BROWSER_ARTIFACT_PREFIX}{artifact_id}");
    let bytes = app
        .storage
        .load_raw_artifact(&caller.tenant_id, run, &role)
        .await
        .map_err(result_error)?
        .ok_or_else(|| status(StatusCode::NOT_FOUND, "NOT_FOUND", "no such artifact"))?;

    let content_type = content_type_for(&artifact_id);
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok((StatusCode::OK, headers, Bytes::from(bytes)).into_response())
}
