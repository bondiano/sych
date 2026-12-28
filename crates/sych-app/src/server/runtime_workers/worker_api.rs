//! Dedicated worker protocol HTTP endpoints (`/v1/worker/*`) authenticated exclusively by
//! hashed worker bearer tokens. Workers never receive publishing credentials or review authority.

use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use sych_core::api::{
    ClaimAssignmentRequest, ClaimAssignmentResponse, ClaimedAssignment, FailAssignmentRequest,
    FailAssignmentResponse, RenewAssignmentRequest, RenewAssignmentResponse,
    SubmitAssignmentResultRequest, SubmitAssignmentResultResponse, WorkerHeartbeatRequest,
    WorkerHeartbeatResponse,
};
use sych_core::config::DEFAULT_MAX_REMOTE_RESULT_BYTES;
use sych_core::runtime_dispatch::{
    EvidenceRejection, WorkerRegistration, WorkerStatus, redact_result_envelope,
};
use sych_core::{AssignmentId, Redactor, sha256};
use sych_storage::{FailAssignment, SubmitResultOutcome};
use uuid::Uuid;

use super::super::App;
use super::super::api::{now, parse, status, storage_error};
use super::super::error::ApiError;
use super::super::views::{invalid, not_found};

const DEFAULT_LEASE_SECONDS: i64 = 60;
const MAX_LEASE_SECONDS: i64 = 600;

async fn authenticate_worker(
    app: &App,
    headers: &HeaderMap,
) -> Result<WorkerRegistration, ApiError> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            status(
                StatusCode::UNAUTHORIZED,
                "UNAUTHORIZED",
                "worker bearer token is required",
            )
        })?;
    let hash = sha256(token.as_bytes()).to_string();
    let worker = app
        .storage
        .worker_by_token_sha256(&hash)
        .await
        .map_err(|e| storage_error(&e))?
        .ok_or_else(|| {
            status(
                StatusCode::UNAUTHORIZED,
                "UNAUTHORIZED",
                "unknown worker bearer token",
            )
        })?;
    if worker.status == WorkerStatus::Revoked {
        return Err(status(
            StatusCode::FORBIDDEN,
            "WORKER_REVOKED",
            "worker credentials have been revoked",
        ));
    }

    Ok(worker)
}

fn parse_assignment_id(raw: &str) -> Result<AssignmentId, ApiError> {
    raw.parse::<Uuid>()
        .map(AssignmentId)
        .map_err(|_| invalid("assignment_id must be a valid UUID"))
}

fn bounded_lease(app: &App, requested: Option<u32>) -> i64 {
    let configured = app
        .execution
        .remote_dispatch
        .as_ref()
        .map_or(DEFAULT_LEASE_SECONDS, |r| i64::from(r.lease_seconds));
    requested
        .map_or(configured, i64::from)
        .clamp(5, MAX_LEASE_SECONDS)
}

fn max_result_bytes(app: &App) -> usize {
    let raw = app
        .execution
        .remote_dispatch
        .as_ref()
        .map_or(DEFAULT_MAX_REMOTE_RESULT_BYTES, |r| r.max_result_bytes);
    usize::try_from(raw).unwrap_or(1_048_576)
}

/// `POST /v1/worker/heartbeat`.
pub async fn heartbeat(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<WorkerHeartbeatResponse>, ApiError> {
    let worker = authenticate_worker(&app, &headers).await?;
    let req: WorkerHeartbeatRequest = if body.is_empty() {
        WorkerHeartbeatRequest::default()
    } else {
        parse(&body)?
    };
    let updated = app
        .storage
        .heartbeat_worker(
            &worker.tenant_id,
            worker.worker_id,
            req.capacity,
            req.profiles.as_deref(),
            req.platforms.as_deref(),
            now(&app),
        )
        .await
        .map_err(|e| storage_error(&e))?
        .ok_or_else(|| {
            status(
                StatusCode::FORBIDDEN,
                "WORKER_REVOKED",
                "worker is no longer active",
            )
        })?;
    Ok(Json(WorkerHeartbeatResponse {
        worker_id: updated.worker_id,
        status: updated.status,
        last_heartbeat_at: updated.last_heartbeat_at,
    }))
}

/// `POST /v1/worker/assignments/claim`.
pub async fn claim(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<ClaimAssignmentResponse>, ApiError> {
    let worker = authenticate_worker(&app, &headers).await?;
    let req: ClaimAssignmentRequest = if body.is_empty() {
        ClaimAssignmentRequest::default()
    } else {
        parse(&body)?
    };
    if worker.status != WorkerStatus::Active {
        return Ok(Json(ClaimAssignmentResponse { claimed: None }));
    }

    let lease_seconds = bounded_lease(&app, req.lease_seconds);
    let claimed = app
        .storage
        .claim_assignment(
            &worker.tenant_id,
            worker.worker_id,
            lease_seconds,
            now(&app),
        )
        .await
        .map_err(|e| storage_error(&e))?
        .map(|row| ClaimedAssignment {
            assignment: row.assignment,
            payload: row.payload,
        });
    Ok(Json(ClaimAssignmentResponse { claimed }))
}

/// `POST /v1/worker/assignments/{assignment_id}/renew`.
pub async fn renew(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(assignment_id_raw): Path<String>,
    body: Bytes,
) -> Result<Json<RenewAssignmentResponse>, ApiError> {
    let worker = authenticate_worker(&app, &headers).await?;
    let assignment_id = parse_assignment_id(&assignment_id_raw)?;
    let req: RenewAssignmentRequest = parse(&body)?;
    let lease_seconds = bounded_lease(&app, req.lease_seconds);
    let lease_until = app
        .storage
        .renew_assignment_lease(
            &worker.tenant_id,
            assignment_id,
            worker.worker_id,
            req.lease_epoch,
            lease_seconds,
            now(&app),
        )
        .await
        .map_err(|e| storage_error(&e))?;
    Ok(Json(RenewAssignmentResponse {
        assignment_id,
        renewed: lease_until.is_some(),
        lease_until,
    }))
}

/// `POST /v1/worker/assignments/{assignment_id}/result`.
pub async fn submit_result(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(assignment_id_raw): Path<String>,
    body: Bytes,
) -> Result<Json<SubmitAssignmentResultResponse>, ApiError> {
    let worker = authenticate_worker(&app, &headers).await?;
    let assignment_id = parse_assignment_id(&assignment_id_raw)?;
    let req: SubmitAssignmentResultRequest = parse(&body)?;
    if req.envelope.assignment_id != assignment_id {
        return Err(invalid("envelope assignment_id does not match URL path"));
    }

    let limit = max_result_bytes(&app);
    let redacted = redact_result_envelope(req.envelope, Redactor::builtin());
    match app
        .storage
        .submit_assignment_result(
            &worker.tenant_id,
            worker.worker_id,
            &redacted,
            limit,
            now(&app),
        )
        .await
        .map_err(|e| storage_error(&e))?
    {
        SubmitResultOutcome::Accepted => Ok(Json(SubmitAssignmentResultResponse {
            assignment_id,
            accepted: true,
        })),
        SubmitResultOutcome::NotFound => Err(not_found()),
        SubmitResultOutcome::Rejected(rejection) => Err(map_rejection(&rejection)),
    }
}

/// `POST /v1/worker/assignments/{assignment_id}/fail`.
pub async fn fail(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(assignment_id_raw): Path<String>,
    body: Bytes,
) -> Result<Json<FailAssignmentResponse>, ApiError> {
    let worker = authenticate_worker(&app, &headers).await?;
    let assignment_id = parse_assignment_id(&assignment_id_raw)?;
    let req: FailAssignmentRequest = parse(&body)?;
    let clean_detail = Redactor::builtin().redact(&req.detail);
    let formatted = if req.code.trim().is_empty() {
        clean_detail.into_owned()
    } else {
        format!("{}: {clean_detail}", req.code.trim())
    };
    let outcome = app
        .storage
        .fail_assignment(
            &FailAssignment {
                tenant_id: &worker.tenant_id,
                assignment_id,
                worker_id: worker.worker_id,
                lease_epoch: req.lease_epoch,
                error: &formatted,
                retryable: req.retryable,
            },
            now(&app),
        )
        .await
        .map_err(|e| storage_error(&e))?;
    Ok(Json(FailAssignmentResponse {
        assignment_id,
        recorded: outcome.recorded,
        requeued: outcome.requeued,
    }))
}

fn map_rejection(rejection: &EvidenceRejection) -> ApiError {
    match rejection {
        EvidenceRejection::TenantMismatch { .. } | EvidenceRejection::WorkerRevoked(_) => {
            status(StatusCode::FORBIDDEN, "FORBIDDEN", rejection.to_string())
        }
        EvidenceRejection::PayloadTooLarge { .. } => status(
            StatusCode::PAYLOAD_TOO_LARGE,
            "PAYLOAD_TOO_LARGE",
            rejection.to_string(),
        ),
        EvidenceRejection::NotClaimed(_)
        | EvidenceRejection::WorkerMismatch { .. }
        | EvidenceRejection::StaleLeaseEpoch { .. }
        | EvidenceRejection::StaleGeneration { .. }
        | EvidenceRejection::LeaseExpired { .. }
        | EvidenceRejection::DeadlineExceeded { .. } => status(
            StatusCode::CONFLICT,
            "STALE_ASSIGNMENT",
            rejection.to_string(),
        ),
        EvidenceRejection::AssignmentIdMismatch { .. }
        | EvidenceRejection::EnvironmentMismatch { .. }
        | EvidenceRejection::CommitMismatch { .. }
        | EvidenceRejection::SideMismatch { .. }
        | EvidenceRejection::InputDigestMismatch { .. }
        | EvidenceRejection::ProfileMismatch { .. }
        | EvidenceRejection::ScenarioMismatch { .. }
        | EvidenceRejection::SecretLeakDetected(_) => status(
            StatusCode::UNPROCESSABLE_ENTITY,
            "EVIDENCE_REJECTED",
            rejection.to_string(),
        ),
    }
}
