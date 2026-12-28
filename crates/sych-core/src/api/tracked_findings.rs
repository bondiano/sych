//! `/v1` repository tracked-findings DTOs and `OpenAPI` paths (`#365`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::Finding;
use crate::tracked_findings::{
    TrackedCheckOutcome, TrackedFindingState, TrackedObservationKind, TrackedSourceKind,
};

use super::{Repository, component};

/// Counts across tracked findings for the active scope and non-state filters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackedFindingCounts {
    pub total: i64,
    pub open: i64,
    pub with_proposed_fix: i64,
    pub resolved: i64,
    pub obsolete: i64,
    pub accepted_risk: i64,
}

/// Summary of one repository-level tracked finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackedFindingSummary {
    pub id: i64,
    pub repository: Repository,
    pub target_branch: String,
    pub fingerprint: String,
    pub state: TrackedFindingState,
    pub category: String,
    pub severity: String,
    pub title: String,
    pub rule_id: Option<String>,
    pub rule_version: Option<i64>,
    pub path: Option<String>,
    pub start_line: Option<i64>,
    pub end_line: Option<i64>,
    pub first_change_id: i64,
    pub first_change_number: Option<i64>,
    pub first_run_id: String,
    pub first_finding_id: String,
    pub first_finding_row_id: Option<i64>,
    pub first_head_sha: String,
    pub first_merge_commit_sha: Option<String>,
    pub first_evidence_ids: Vec<String>,
    pub first_seen_at: i64,
    pub age_seconds: i64,
    pub last_checked_at: i64,
    pub last_checked_run_id: Option<String>,
    pub last_checked_change_id: Option<i64>,
    pub last_checked_change_number: Option<i64>,
    pub last_check_outcome: TrackedCheckOutcome,
    pub last_check_reason: Option<String>,
    pub proposed_fix_change_id: Option<i64>,
    pub proposed_fix_change_number: Option<i64>,
    pub proposed_fix_run_id: Option<String>,
    pub proposed_fix_basis: Option<String>,
    pub proposed_fix_at: Option<i64>,
    pub resolved_change_id: Option<i64>,
    pub resolved_change_number: Option<i64>,
    pub resolved_run_id: Option<String>,
    pub resolved_head_sha: Option<String>,
    pub resolved_merge_commit_sha: Option<String>,
    pub resolved_basis: Option<String>,
    pub resolved_evidence_ids: Vec<String>,
    pub resolved_at: Option<i64>,
    pub accepted_by: Option<String>,
    pub accepted_reason: Option<String>,
    pub accepted_at: Option<i64>,
    pub updated_at: i64,
}

/// One append-only observation recorded on a tracked finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackedFindingObservation {
    pub id: i64,
    pub kind: TrackedObservationKind,
    pub source_kind: TrackedSourceKind,
    pub change_id: Option<i64>,
    pub change_number: Option<i64>,
    pub run_id: Option<String>,
    pub finding_id: Option<String>,
    pub finding_row_id: Option<i64>,
    pub head_sha: Option<String>,
    pub merge_commit_sha: Option<String>,
    pub rule_version: Option<i64>,
    pub outcome: TrackedCheckOutcome,
    pub reason: String,
    pub actor: Option<String>,
    pub evidence_ids: Vec<String>,
    pub at: i64,
}

/// `GET /v1/tracked-findings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackedFindingListResponse {
    pub items: Vec<TrackedFindingSummary>,
    pub next_before: Option<i64>,
    pub counts: TrackedFindingCounts,
}

/// `GET /v1/tracked-findings/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackedFindingDetail {
    pub summary: TrackedFindingSummary,
    pub observations: Vec<TrackedFindingObservation>,
    /// Original finding payload from the immutable originating run result when still retained.
    pub original_finding: Option<Finding>,
}

/// `POST /v1/tracked-findings/{id}/accept-risk`: explicitly accept risk on an open tracked
/// finding, keeping risk acceptance distinct from a verified fix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AcceptTrackedFindingRiskRequest {
    pub reason: String,
}

pub(super) fn paths(
    c: &mut Map<String, Value>,
    op: &impl Fn(&str, Option<&Value>, u16, &Value, bool, &[u16]) -> Value,
) -> Map<String, Value> {
    let list_out = component::<TrackedFindingListResponse>(c, "TrackedFindingListResponse");
    let detail_out = component::<TrackedFindingDetail>(c, "TrackedFindingDetail");
    let summary_out = component::<TrackedFindingSummary>(c, "TrackedFindingSummary");
    let accept_in =
        component::<AcceptTrackedFindingRiskRequest>(c, "AcceptTrackedFindingRiskRequest");

    let mut list_op = op(
        "List repository-level tracked findings across merged pull requests with filterable counts",
        None,
        200,
        &list_out,
        false,
        &[400, 401, 403, 404, 503],
    );
    list_op["parameters"] = json!([
        {"name": "repository_id", "in": "query", "required": false, "description": "only this repository", "schema": {"type": "integer"}},
        {"name": "target_branch", "in": "query", "required": false, "description": "only this target branch", "schema": {"type": "string"}},
        {"name": "state", "in": "query", "required": false, "description": "`OPEN`, `RESOLVED`, `OBSOLETE` or `ACCEPTED_RISK`", "schema": {"type": "string"}},
        {"name": "severity", "in": "query", "required": false, "description": "finding severity", "schema": {"type": "string"}},
        {"name": "category", "in": "query", "required": false, "description": "`DEFECT` or `RULE_VIOLATION`", "schema": {"type": "string"}},
        {"name": "rule_id", "in": "query", "required": false, "description": "only this rule", "schema": {"type": "string"}},
        {"name": "path", "in": "query", "required": false, "description": "substring match on file path", "schema": {"type": "string"}},
        {"name": "before", "in": "query", "required": false, "description": "the `next_before` of the previous page", "schema": {"type": "integer"}},
        {"name": "limit", "in": "query", "required": false, "description": "1 to 200, 50 by default", "schema": {"type": "integer"}}
    ]);

    let mut out = Map::new();
    out.insert("/v1/tracked-findings".into(), json!({"get": list_op}));
    out.insert(
        "/v1/tracked-findings/{id}".into(),
        json!({
            "get": op(
                "One repository tracked finding with its append-only observation history and original finding details",
                None,
                200,
                &detail_out,
                false,
                &[400, 401, 403, 404, 503],
            )
        }),
    );
    out.insert(
        "/v1/tracked-findings/{id}/accept-risk".into(),
        json!({
            "post": op(
                "Record explicit risk acceptance for an open tracked finding, distinct from a verified fix (triage)",
                Some(&accept_in),
                200,
                &summary_out,
                true,
                &[400, 401, 403, 404, 409, 503],
            )
        }),
    );
    out
}
