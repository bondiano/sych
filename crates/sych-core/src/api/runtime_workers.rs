//! `/v1` operator management and worker protocol DTOs and `OpenAPI` paths (`#372`).
//!
//! Operator endpoints (`/v1/admin/workers*`, `/v1/admin/assignments`, `/v1/admin/environments`)
//! require an operator who maintains every repository of the tenant plus `Idempotency-Key` on
//! mutations. Worker protocol endpoints (`/v1/worker/*`) authenticate strictly with a worker's
//! own bearer token and never expose publishing credentials or review decisions.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::runtime_dispatch::{
    AssignmentPayload, AssignmentResultEnvelope, CheckAssignment, WorkerRegistration, WorkerStatus,
};
use crate::runtime_env::EnvironmentTemplateRecord;
use crate::{AssignmentId, WorkerId};

use super::component;

/// `POST /v1/admin/workers`: register a new isolated execution worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RegisterWorkerRequest {
    pub name: String,
    pub profiles: Vec<String>,
    #[serde(default)]
    pub platforms: Vec<String>,
    pub capacity: u32,
}

/// Response of `POST /v1/admin/workers`: returns the one-time bearer token alongside worker metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegisterWorkerResponse {
    pub worker: WorkerRegistration,
    /// One-time worker bearer token; only its SHA-256 hash is stored by the server.
    pub token: String,
}

/// `GET /v1/admin/workers`: registered workers of the caller's tenant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkerListResponse {
    pub items: Vec<WorkerRegistration>,
}

/// `POST /v1/admin/workers/{worker_id}/drain`: stop assigning new work to a worker.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DrainWorkerRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `POST /v1/admin/workers/{worker_id}/revoke`: immediately revoke a worker and reclaim its leases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevokeWorkerRequest {
    pub reason: String,
}

/// Response of `POST /v1/admin/workers/{worker_id}/revoke`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RevokeWorkerResponse {
    pub worker: WorkerRegistration,
    pub reclaimed_assignments: u64,
}

/// `GET /v1/admin/assignments`: bounded check assignments of the caller's tenant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AssignmentListResponse {
    pub items: Vec<CheckAssignment>,
}

/// `GET /v1/admin/environments`: cached clean environment templates of the caller's tenant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EnvironmentTemplateListResponse {
    pub items: Vec<EnvironmentTemplateRecord>,
}

/// `POST /v1/worker/heartbeat`: worker liveness and capability refresh.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerHeartbeatRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profiles: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platforms: Option<Vec<String>>,
}

/// Response of `POST /v1/worker/heartbeat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkerHeartbeatResponse {
    pub worker_id: WorkerId,
    pub status: WorkerStatus,
    pub last_heartbeat_at: i64,
}

/// `POST /v1/worker/assignments/claim`: request one matching queued assignment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClaimAssignmentRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_seconds: Option<u32>,
}

/// One claimed assignment with its secret-free execution payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClaimedAssignment {
    pub assignment: CheckAssignment,
    pub payload: AssignmentPayload,
}

/// Response of `POST /v1/worker/assignments/claim`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClaimAssignmentResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed: Option<ClaimedAssignment>,
}

/// `POST /v1/worker/assignments/{assignment_id}/renew`: extend a held assignment lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RenewAssignmentRequest {
    pub lease_epoch: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_seconds: Option<u32>,
}

/// Response of `POST /v1/worker/assignments/{assignment_id}/renew`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RenewAssignmentResponse {
    pub assignment_id: AssignmentId,
    pub renewed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_until: Option<i64>,
}

/// `POST /v1/worker/assignments/{assignment_id}/result`: submit redacted evidence for validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubmitAssignmentResultRequest {
    pub envelope: AssignmentResultEnvelope,
}

/// Response of `POST /v1/worker/assignments/{assignment_id}/result`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SubmitAssignmentResultResponse {
    pub assignment_id: AssignmentId,
    pub accepted: bool,
}

/// `POST /v1/worker/assignments/{assignment_id}/fail`: report execution or setup failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FailAssignmentRequest {
    pub lease_epoch: i64,
    pub code: String,
    pub detail: String,
    #[serde(default)]
    pub retryable: bool,
}

/// Response of `POST /v1/worker/assignments/{assignment_id}/fail`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FailAssignmentResponse {
    pub assignment_id: AssignmentId,
    pub recorded: bool,
    pub requeued: bool,
}

pub(super) fn paths(
    c: &mut Map<String, Value>,
    op: &impl Fn(&str, Option<&Value>, u16, &Value, bool, &[u16]) -> Value,
) -> Map<String, Value> {
    let mut out = admin_paths(c, op);
    out.extend(worker_paths(c, op));
    out
}

fn admin_paths(
    c: &mut Map<String, Value>,
    op: &impl Fn(&str, Option<&Value>, u16, &Value, bool, &[u16]) -> Value,
) -> Map<String, Value> {
    let reg_in = component::<RegisterWorkerRequest>(c, "RegisterWorkerRequest");
    let reg_out = component::<RegisterWorkerResponse>(c, "RegisterWorkerResponse");
    let worker_list = component::<WorkerListResponse>(c, "WorkerListResponse");
    let worker_reg = component::<WorkerRegistration>(c, "WorkerRegistration");
    let drain_in = component::<DrainWorkerRequest>(c, "DrainWorkerRequest");
    let revoke_in = component::<RevokeWorkerRequest>(c, "RevokeWorkerRequest");
    let revoke_out = component::<RevokeWorkerResponse>(c, "RevokeWorkerResponse");
    let assign_list = component::<AssignmentListResponse>(c, "AssignmentListResponse");
    let env_list =
        component::<EnvironmentTemplateListResponse>(c, "EnvironmentTemplateListResponse");

    let mut out = Map::new();
    out.insert(
        "/v1/admin/workers".into(),
        json!({
            "get": op(
                "List registered remote execution workers of the tenant (operator)",
                None,
                200,
                &worker_list,
                false,
                &[401, 403, 503],
            ),
            "post": op(
                "Register an isolated execution worker and return its one-time bearer token (operator)",
                Some(&reg_in),
                201,
                &reg_out,
                true,
                &[400, 401, 403, 409, 503],
            ),
        }),
    );
    out.insert(
        "/v1/admin/workers/{worker_id}/drain".into(),
        json!({
            "post": op(
                "Drain a remote execution worker so it stops claiming new assignments (operator)",
                Some(&drain_in),
                200,
                &worker_reg,
                true,
                &[400, 401, 403, 404, 409, 503],
            )
        }),
    );
    out.insert(
        "/v1/admin/workers/{worker_id}/revoke".into(),
        json!({
            "post": op(
                "Revoke a remote execution worker and immediately reclaim its active leases (operator)",
                Some(&revoke_in),
                200,
                &revoke_out,
                true,
                &[400, 401, 403, 404, 409, 503],
            )
        }),
    );
    out.insert(
        "/v1/admin/assignments".into(),
        json!({
            "get": op(
                "List bounded remote check assignments of the tenant (operator)",
                None,
                200,
                &assign_list,
                false,
                &[401, 403, 503],
            )
        }),
    );
    out.insert(
        "/v1/admin/environments".into(),
        json!({
            "get": op(
                "List scoped clean runtime environment templates of the tenant (operator)",
                None,
                200,
                &env_list,
                false,
                &[401, 403, 503],
            )
        }),
    );
    out
}

fn worker_paths(
    c: &mut Map<String, Value>,
    op: &impl Fn(&str, Option<&Value>, u16, &Value, bool, &[u16]) -> Value,
) -> Map<String, Value> {
    let hb_in = component::<WorkerHeartbeatRequest>(c, "WorkerHeartbeatRequest");
    let hb_out = component::<WorkerHeartbeatResponse>(c, "WorkerHeartbeatResponse");
    let claim_in = component::<ClaimAssignmentRequest>(c, "ClaimAssignmentRequest");
    let claim_out = component::<ClaimAssignmentResponse>(c, "ClaimAssignmentResponse");
    let renew_in = component::<RenewAssignmentRequest>(c, "RenewAssignmentRequest");
    let renew_out = component::<RenewAssignmentResponse>(c, "RenewAssignmentResponse");
    let submit_in = component::<SubmitAssignmentResultRequest>(c, "SubmitAssignmentResultRequest");
    let submit_out =
        component::<SubmitAssignmentResultResponse>(c, "SubmitAssignmentResultResponse");
    let fail_in = component::<FailAssignmentRequest>(c, "FailAssignmentRequest");
    let fail_out = component::<FailAssignmentResponse>(c, "FailAssignmentResponse");

    let worker_op = |summary: &str, body: &Value, response: &Value, fail: &[u16]| {
        let mut operation = op(summary, Some(body), 200, response, false, fail);
        operation["security"] = json!([{"bearer": []}]);
        operation
    };
    let mut out = Map::new();
    out.insert(
        "/v1/worker/heartbeat".into(),
        json!({
            "post": worker_op(
                "Worker liveness heartbeat and capability refresh (worker bearer token)",
                &hb_in,
                &hb_out,
                &[400, 401, 403, 503],
            )
        }),
    );
    out.insert(
        "/v1/worker/assignments/claim".into(),
        json!({
            "post": worker_op(
                "Claim one queued assignment matching this worker's tenant, profiles, platform, and capacity",
                &claim_in,
                &claim_out,
                &[400, 401, 403, 503],
            )
        }),
    );
    out.insert(
        "/v1/worker/assignments/{assignment_id}/renew".into(),
        json!({
            "post": worker_op(
                "Renew the active lease of a claimed assignment (fenced by lease_epoch)",
                &renew_in,
                &renew_out,
                &[400, 401, 403, 404, 409, 503],
            )
        }),
    );
    out.insert(
        "/v1/worker/assignments/{assignment_id}/result".into(),
        json!({
            "post": worker_op(
                "Submit redacted evidence for a claimed assignment (validated against assignment and fence)",
                &submit_in,
                &submit_out,
                &[400, 401, 403, 404, 409, 413, 422, 503],
            )
        }),
    );
    out.insert(
        "/v1/worker/assignments/{assignment_id}/fail".into(),
        json!({
            "post": worker_op(
                "Report execution or environment setup failure for a claimed assignment",
                &fail_in,
                &fail_out,
                &[400, 401, 403, 404, 409, 503],
            )
        }),
    );
    out
}
