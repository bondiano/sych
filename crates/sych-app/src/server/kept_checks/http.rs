//! `/v1` HTTP handlers for listing, creating, and retiring kept regression checks (`#362`).

use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Deserialize;
use sych_core::KeptCheckId;
use sych_core::api::{
    CreateKeptCheckRequest, CreateKeptCheckResponse, KeptCheckListResponse, RetireKeptCheckRequest,
    RetireKeptCheckResponse,
};
use sych_core::config::ApiRole;
use sych_core::kept_checks::KeptCheckState;
use sych_storage::SaveKeptCheckOutcome;
use uuid::Uuid;

use super::super::App;
use super::super::api::{Caller, idempotent, now, parse, status, storage_error, to_value};
use super::super::error::ApiError;
use super::super::views::{grants, invalid, not_found, readable, visibility};
use super::{KeepTarget, persist_kept_finding};

#[derive(Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    state: Option<String>,
}

/// `GET /v1/repositories/{id}/kept-checks`.
pub async fn list(
    State(app): State<Arc<App>>,
    caller: Caller,
    Path(id): Path<i64>,
    Query(query): Query<ListQuery>,
) -> Result<Json<KeptCheckListResponse>, ApiError> {
    let state = match query.state.as_deref() {
        None => None,
        Some(raw) => Some(
            KeptCheckState::parse_stored(raw)
                .ok_or_else(|| invalid("state must be ACTIVE or RETIRED"))?,
        ),
    };
    let visible = grants(&app, &caller).await?;
    if !visible.iter().any(|g| g.repository.id == id) {
        return Err(not_found());
    }

    let ids = readable(&app, &caller).await?;
    let items = app
        .storage
        .list_kept_checks(visibility(&caller, ids.as_deref()), id, state)
        .await
        .map_err(|e| storage_error(&e))?;
    Ok(Json(KeptCheckListResponse { items }))
}

/// `POST /v1/repositories/{id}/kept-checks` (maintainer).
pub async fn create(
    State(app): State<Arc<App>>,
    caller: Caller,
    Path(id): Path<i64>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    caller.need(ApiRole::Maintainer)?;
    let req: CreateKeptCheckRequest = parse(&body)?;
    let visible = grants(&app, &caller).await?;
    let Some(grant) = visible.into_iter().find(|g| g.repository.id == id) else {
        return Err(not_found());
    };
    caller
        .scope(
            &app,
            Some(&grant.repository.connection_id),
            Some(&grant.repository.full_name),
            ApiRole::Maintainer,
        )
        .await?;

    let run = app
        .storage
        .run_view(&caller.tenant_id, &req.run_id.to_string())
        .await
        .map_err(|e| storage_error(&e))?
        .ok_or_else(not_found)?;
    let change = app
        .storage
        .change(run.change_id)
        .await
        .map_err(|e| storage_error(&e))?;
    if change.repository_id != id {
        return Err(not_found());
    }

    let at = now(&app);
    idempotent(
        &app,
        &caller,
        "POST /v1/repositories/:id/kept-checks",
        &format!("{id}/{}/{}", req.run_id, req.finding_id),
        &headers,
        &body,
        || async {
            let (check, outcome) = persist_kept_finding(
                &app.storage,
                &app.execution,
                &KeepTarget {
                    tenant_id: &caller.tenant_id,
                    repository_id: id,
                    access_scope: &change.partition.access_scope,
                    source_change_id: Some(change.id),
                    source_change_number: Some(change.number),
                    run_id: req.run_id,
                    finding_id: req.finding_id,
                    scope_override: &req.scope_paths,
                    actor: &caller.actor,
                    now: at,
                },
            )
            .await
            .map_err(|reason| status(StatusCode::UNPROCESSABLE_ENTITY, "KEEP_REFUSED", reason))?;
            let resp = CreateKeptCheckResponse {
                check,
                deduplicated: outcome == SaveKeptCheckOutcome::Deduplicated,
            };
            Ok((StatusCode::CREATED, to_value(&resp)?))
        },
    )
    .await
}

/// `POST /v1/kept-checks/{check_id}/retire` (maintainer).
pub async fn retire(
    State(app): State<Arc<App>>,
    caller: Caller,
    Path(check_id_raw): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    caller.need(ApiRole::Maintainer)?;
    let req: RetireKeptCheckRequest = parse(&body)?;
    if req.reason.trim().is_empty() {
        return Err(invalid("reason must not be empty"));
    }

    let check_id = check_id_raw
        .parse::<Uuid>()
        .map(KeptCheckId)
        .map_err(|_| invalid("check_id must be a valid UUID"))?;
    let ids = readable(&app, &caller).await?;
    let vis = visibility(&caller, ids.as_deref());
    let check = app
        .storage
        .get_kept_check(vis, check_id)
        .await
        .map_err(|e| storage_error(&e))?
        .ok_or_else(not_found)?;
    let visible = grants(&app, &caller).await?;
    let Some(grant) = visible
        .into_iter()
        .find(|g| g.repository.id == check.repository_id)
    else {
        return Err(not_found());
    };
    caller
        .scope(
            &app,
            Some(&grant.repository.connection_id),
            Some(&grant.repository.full_name),
            ApiRole::Maintainer,
        )
        .await?;

    let at = now(&app);
    idempotent(
        &app,
        &caller,
        "POST /v1/kept-checks/:check_id/retire",
        &check_id.to_string(),
        &headers,
        &body,
        || async {
            let outcome = app
                .storage
                .retire_kept_check(vis, check_id, &caller.actor, req.reason.trim(), at)
                .await
                .map_err(|e| storage_error(&e))?
                .ok_or_else(not_found)?;
            let resp = RetireKeptCheckResponse {
                check_id: outcome.check_id,
                state: outcome.state,
                already_retired: outcome.already_retired,
            };
            Ok((StatusCode::OK, to_value(&resp)?))
        },
    )
    .await
}
