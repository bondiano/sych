//! `/v1/tracked-findings` HTTP handlers (`#365`).

use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Deserialize;
use sych_core::RunId;
use sych_core::api::{
    AcceptTrackedFindingRiskRequest, TrackedFindingDetail, TrackedFindingListResponse,
};
use sych_core::config::ApiRole;
use sych_core::tracked_findings::TrackedFindingState;
use sych_storage::{StorageError, TrackedFindingFilter};

use super::super::App;
use super::super::api::{Caller, idempotent, now, parse, status, storage_error, to_value};
use super::super::error::ApiError;
use super::super::views::{invalid, limit, not_found, readable, visibility};

#[derive(Deserialize)]
pub struct TrackedFindingQuery {
    repository_id: Option<i64>,
    target_branch: Option<String>,
    state: Option<String>,
    severity: Option<String>,
    category: Option<String>,
    rule_id: Option<String>,
    path: Option<String>,
    before: Option<i64>,
    limit: Option<i64>,
}

/// `GET /v1/tracked-findings`.
pub async fn list(
    State(app): State<Arc<App>>,
    caller: Caller,
    Query(q): Query<TrackedFindingQuery>,
) -> Result<Json<TrackedFindingListResponse>, ApiError> {
    caller.need(ApiRole::Reader)?;
    let state = match q.state.as_deref() {
        None => None,
        Some(raw) => Some(
            TrackedFindingState::parse_stored(raw)
                .ok_or_else(|| invalid("state is OPEN, RESOLVED, OBSOLETE or ACCEPTED_RISK"))?,
        ),
    };
    let filter = TrackedFindingFilter {
        repository_id: q.repository_id,
        target_branch: q.target_branch,
        state,
        severity: q.severity,
        category: q.category,
        rule_id: q.rule_id,
        path: q.path,
        before: q.before,
        limit: limit(q.limit)?,
    };
    let ids = readable(&app, &caller).await?;
    let resp = app
        .storage
        .tracked_findings(
            visibility(&caller, ids.as_deref()),
            &filter,
            now(&app).as_second(),
        )
        .await
        .map_err(|e| storage_error(&e))?;
    Ok(Json(resp))
}

/// `GET /v1/tracked-findings/{id}`.
pub async fn detail(
    State(app): State<Arc<App>>,
    caller: Caller,
    Path(id): Path<i64>,
) -> Result<Json<TrackedFindingDetail>, ApiError> {
    caller.need(ApiRole::Reader)?;
    let ids = readable(&app, &caller).await?;
    let s = &app.storage;
    let (summary, observations) = s
        .tracked_finding(
            visibility(&caller, ids.as_deref()),
            id,
            now(&app).as_second(),
        )
        .await
        .map_err(|e| storage_error(&e))?
        .ok_or_else(not_found)?;
    let run = RunId(
        summary
            .first_run_id
            .parse()
            .map_err(|_| storage_error(&"tracked finding names a malformed run"))?,
    );
    let original_finding = match s.load_result(&caller.tenant_id, run).await {
        Ok(result) => result
            .findings
            .into_iter()
            .find(|f| f.id.to_string() == summary.first_finding_id),
        Err(StorageError::ArtifactUnavailable(_) | StorageError::NotCompleted { .. }) => None,
        Err(e) => return Err(storage_error(&e)),
    };
    Ok(Json(TrackedFindingDetail {
        summary,
        observations,
        original_finding,
    }))
}

/// `POST /v1/tracked-findings/{id}/accept-risk`: explicitly accept risk on an open tracked
/// finding, distinct from a verified fix.
pub async fn accept_risk(
    State(app): State<Arc<App>>,
    caller: Caller,
    Path(id): Path<i64>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    caller.need(ApiRole::Triage)?;
    let req: AcceptTrackedFindingRiskRequest = parse(&body)?;
    let reason = req.reason.trim();
    if reason.is_empty() {
        return Err(invalid("reason must not be empty"));
    }

    let ids = readable(&app, &caller).await?;
    let vis = visibility(&caller, ids.as_deref());
    let (summary, _) = app
        .storage
        .tracked_finding(vis, id, now(&app).as_second())
        .await
        .map_err(|e| storage_error(&e))?
        .ok_or_else(not_found)?;
    caller
        .scope(
            &app,
            Some(&summary.repository.connection_id),
            Some(&summary.repository.full_name),
            ApiRole::Triage,
        )
        .await?;

    let reason = reason.to_owned();
    idempotent(
        &app,
        &caller,
        "POST /v1/tracked-findings/:id/accept-risk",
        &id.to_string(),
        &headers,
        &body,
        || async {
            let updated = app
                .storage
                .accept_tracked_finding_risk(vis, id, &caller.actor, &reason, now(&app).as_second())
                .await
                .map_err(|e| match e {
                    StorageError::Conflict(msg) => {
                        status(StatusCode::CONFLICT, "INVALID_STATE", msg)
                    }
                    other => storage_error(&other),
                })?
                .ok_or_else(not_found)?;
            Ok((StatusCode::OK, to_value(&updated)?))
        },
    )
    .await
}
