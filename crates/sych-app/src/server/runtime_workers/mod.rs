//! Isolated execution worker management (`/v1/admin/workers*`, `/v1/admin/assignments`,
//! `/v1/admin/environments`), dedicated worker protocol (`/v1/worker/*`), and
//! [`StorageDispatcher`] (`#372`).

mod dispatcher;
mod worker_api;

use std::fmt::Write;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use sych_core::api::{
    AssignmentListResponse, DrainWorkerRequest, EnvironmentTemplateListResponse,
    RegisterWorkerRequest, RegisterWorkerResponse, RevokeWorkerRequest, RevokeWorkerResponse,
    WorkerListResponse,
};
use sych_core::runtime_dispatch::WorkerRegistration;
use sych_core::runtime_env::DEFAULT_PLATFORM;
use sych_core::{RunId, WorkerId, sha256};
use sych_storage::NewWorker;
use uuid::Uuid;

use super::App;
use super::admin::operator;
use super::api::{Caller, idempotent, now, parse, status, storage_error, to_value};
use super::error::ApiError;
use super::views::{invalid, not_found};

pub use dispatcher::{DispatchContext, StorageDispatcher};
pub use worker_api::{claim, fail, heartbeat, renew, submit_result};

/// Routes for worker administration (`/v1/admin/workers*`, `/v1/admin/assignments`,
/// `/v1/admin/environments`) and the worker protocol (`/v1/worker/*`).
pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/v1/admin/workers", get(list_workers).post(register_worker))
        .route("/v1/admin/workers/{worker_id}/drain", post(drain_worker))
        .route("/v1/admin/workers/{worker_id}/revoke", post(revoke_worker))
        .route("/v1/admin/assignments", get(list_assignments))
        .route("/v1/admin/environments", get(list_environments))
        .route("/v1/worker/heartbeat", post(heartbeat))
        .route("/v1/worker/assignments/claim", post(claim))
        .route("/v1/worker/assignments/{assignment_id}/renew", post(renew))
        .route(
            "/v1/worker/assignments/{assignment_id}/result",
            post(submit_result),
        )
        .route("/v1/worker/assignments/{assignment_id}/fail", post(fail))
}

fn require_operator(caller: &Caller) -> Result<(), ApiError> {
    if operator(caller) {
        Ok(())
    } else {
        Err(status(
            StatusCode::FORBIDDEN,
            "FORBIDDEN",
            "only a maintainer client of every repository manages execution workers",
        ))
    }
}

fn generate_worker_token() -> Result<String, ApiError> {
    let mut bytes = [0_u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| storage_error(&"no system randomness"))?;
    let mut out = String::with_capacity(69);
    out.push_str("sychw_");
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    Ok(out)
}

fn parse_worker_id(raw: &str) -> Result<WorkerId, ApiError> {
    raw.parse::<Uuid>()
        .map(WorkerId)
        .map_err(|_| invalid("worker_id must be a valid UUID"))
}

/// `POST /v1/admin/workers`: register a new isolated execution worker and return its one-time
/// bearer token. Only the SHA-256 hash of the token is stored.
pub async fn register_worker(
    State(app): State<Arc<App>>,
    caller: Caller,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_operator(&caller)?;
    let req: RegisterWorkerRequest = parse(&body)?;
    if req.name.trim().is_empty() {
        return Err(invalid("worker name must not be empty"));
    }

    if req.profiles.is_empty() {
        return Err(invalid("worker must advertise at least one profile"));
    }

    if req.capacity == 0 {
        return Err(invalid("worker capacity must be greater than zero"));
    }

    let platforms = if req.platforms.is_empty() {
        vec![DEFAULT_PLATFORM.to_owned()]
    } else {
        req.platforms.clone()
    };
    let at = now(&app);
    idempotent(
        &app,
        &caller,
        "POST /v1/admin/workers",
        req.name.trim(),
        &headers,
        &body,
        || async {
            let token = generate_worker_token()?;
            let token_hash = sha256(token.as_bytes()).to_string();
            let worker = app
                .storage
                .register_worker(
                    &NewWorker {
                        tenant_id: &caller.tenant_id,
                        name: req.name.trim(),
                        token_sha256: &token_hash,
                        profiles: &req.profiles,
                        platforms: &platforms,
                        capacity: req.capacity,
                        created_by: &caller.actor,
                    },
                    at,
                )
                .await
                .map_err(|e| storage_error(&e))?;
            let resp = RegisterWorkerResponse { worker, token };
            Ok((StatusCode::CREATED, to_value(&resp)?))
        },
    )
    .await
}

/// `GET /v1/admin/workers`: list registered execution workers of the caller's tenant.
pub async fn list_workers(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<Json<WorkerListResponse>, ApiError> {
    require_operator(&caller)?;
    let items = app
        .storage
        .list_workers(&caller.tenant_id)
        .await
        .map_err(|e| storage_error(&e))?;
    Ok(Json(WorkerListResponse { items }))
}

/// `POST /v1/admin/workers/{worker_id}/drain`: stop assigning new checks to a worker.
pub async fn drain_worker(
    State(app): State<Arc<App>>,
    caller: Caller,
    Path(worker_id_raw): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_operator(&caller)?;
    let worker_id = parse_worker_id(&worker_id_raw)?;
    let req: DrainWorkerRequest = if body.is_empty() {
        DrainWorkerRequest::default()
    } else {
        parse(&body)?
    };
    let at = now(&app);
    idempotent(
        &app,
        &caller,
        "POST /v1/admin/workers/:worker_id/drain",
        &worker_id.to_string(),
        &headers,
        &body,
        || async {
            let worker: WorkerRegistration = app
                .storage
                .drain_worker(
                    &caller.tenant_id,
                    worker_id,
                    &caller.actor,
                    req.reason.as_deref(),
                    at,
                )
                .await
                .map_err(|e| storage_error(&e))?
                .ok_or_else(not_found)?;
            Ok((StatusCode::OK, to_value(&worker)?))
        },
    )
    .await
}

/// `POST /v1/admin/workers/{worker_id}/revoke`: immediately revoke a worker and reclaim its
/// active leases so it cannot claim or submit further evidence.
pub async fn revoke_worker(
    State(app): State<Arc<App>>,
    caller: Caller,
    Path(worker_id_raw): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_operator(&caller)?;
    let worker_id = parse_worker_id(&worker_id_raw)?;
    let req: RevokeWorkerRequest = parse(&body)?;
    if req.reason.trim().is_empty() {
        return Err(invalid("reason must not be empty"));
    }

    let at = now(&app);
    idempotent(
        &app,
        &caller,
        "POST /v1/admin/workers/:worker_id/revoke",
        &worker_id.to_string(),
        &headers,
        &body,
        || async {
            let outcome = app
                .storage
                .revoke_worker(
                    &caller.tenant_id,
                    worker_id,
                    &caller.actor,
                    req.reason.trim(),
                    at,
                )
                .await
                .map_err(|e| storage_error(&e))?
                .ok_or_else(not_found)?;
            let resp = RevokeWorkerResponse {
                worker: outcome.worker,
                reclaimed_assignments: outcome.reclaimed_assignments,
            };
            Ok((StatusCode::OK, to_value(&resp)?))
        },
    )
    .await
}

#[derive(Deserialize)]
pub struct AssignmentQuery {
    #[serde(default)]
    run_id: Option<String>,
}

/// `GET /v1/admin/assignments`: list bounded remote check assignments of the caller's tenant.
pub async fn list_assignments(
    State(app): State<Arc<App>>,
    caller: Caller,
    Query(query): Query<AssignmentQuery>,
) -> Result<Json<AssignmentListResponse>, ApiError> {
    require_operator(&caller)?;
    let run_id = match query.run_id.as_deref() {
        None => None,
        Some(raw) => Some(
            raw.parse::<Uuid>()
                .map(RunId)
                .map_err(|_| invalid("run_id must be a valid UUID"))?,
        ),
    };
    let items = app
        .storage
        .list_assignments(&caller.tenant_id, run_id)
        .await
        .map_err(|e| storage_error(&e))?;
    Ok(Json(AssignmentListResponse { items }))
}

/// `GET /v1/admin/environments`: list scoped clean environment templates of the caller's tenant.
pub async fn list_environments(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<Json<EnvironmentTemplateListResponse>, ApiError> {
    require_operator(&caller)?;
    let items = app
        .storage
        .list_environment_templates(&caller.tenant_id)
        .await
        .map_err(|e| storage_error(&e))?;
    Ok(Json(EnvironmentTemplateListResponse { items }))
}
