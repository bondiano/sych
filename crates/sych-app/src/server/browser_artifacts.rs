//! `GET /v1/runs/:id/browser-artifacts/:artifact_id`: access-controlled, retention-bounded
//! download of a redacted browser check artifact with strict sandbox response headers (`#371`).

use std::path::Path as FsPath;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use sych_core::RunId;
use sych_core::config::ApiRole;

use super::App;
use super::api::{Caller, result_error, status, visible_run};
use super::error::ApiError;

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
    let role = format!("browser_artifact/{artifact_id}");
    let bytes = app
        .storage
        .load_raw_artifact(&caller.tenant_id, run, &role)
        .await
        .map_err(result_error)?
        .ok_or_else(|| status(StatusCode::NOT_FOUND, "NOT_FOUND", "no such artifact"))?;

    let ext = FsPath::new(&artifact_id)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let content_type = match ext.as_deref() {
        Some("png") => "image/png",
        Some("json") => "application/json",
        Some("log" | "txt") => "text/plain; charset=utf-8",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    };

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
