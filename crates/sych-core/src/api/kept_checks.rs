//! `/v1` kept-check management DTOs and `OpenAPI` paths (`#362`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::kept_checks::{KeptCheck, KeptCheckState};
use crate::{FindingId, KeptCheckId, RunId};

use super::component;

/// `POST /v1/repositories/{id}/kept-checks`: persist an eligible confirmed regression finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateKeptCheckRequest {
    pub run_id: RunId,
    pub finding_id: FindingId,
    /// Optional explicit scope globs overriding the finding's changed anchor paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope_paths: Vec<String>,
}

/// Response of `POST /v1/repositories/{id}/kept-checks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CreateKeptCheckResponse {
    pub check: KeptCheck,
    /// `true` when an equivalent active check already existed and was returned without creating a duplicate.
    pub deduplicated: bool,
}

/// `POST /v1/kept-checks/{check_id}/retire`: retire an active kept check with an audit reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetireKeptCheckRequest {
    pub reason: String,
}

/// Response of `GET /v1/repositories/{id}/kept-checks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KeptCheckListResponse {
    pub items: Vec<KeptCheck>,
}

/// Response of `POST /v1/kept-checks/{check_id}/retire`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RetireKeptCheckResponse {
    pub check_id: KeptCheckId,
    pub state: KeptCheckState,
    /// `true` when the check was already retired before this request.
    pub already_retired: bool,
}

pub(super) fn paths(
    c: &mut Map<String, Value>,
    op: &impl Fn(&str, Option<&Value>, u16, &Value, bool, &[u16]) -> Value,
) -> Map<String, Value> {
    let list_out = component::<KeptCheckListResponse>(c, "KeptCheckListResponse");
    let create_in = component::<CreateKeptCheckRequest>(c, "CreateKeptCheckRequest");
    let create_out = component::<CreateKeptCheckResponse>(c, "CreateKeptCheckResponse");
    let retire_in = component::<RetireKeptCheckRequest>(c, "RetireKeptCheckRequest");
    let retire_out = component::<RetireKeptCheckResponse>(c, "RetireKeptCheckResponse");

    let mut list_op = op(
        "List kept regression checks of this repository (strictly tenant and access-scope isolated)",
        None,
        200,
        &list_out,
        false,
        &[400, 401, 403, 404, 503],
    );
    list_op["parameters"] = json!([{
        "name": "state",
        "in": "query",
        "required": false,
        "description": "optional state filter: ACTIVE or RETIRED",
        "schema": {"type": "string", "enum": ["ACTIVE", "RETIRED"]}
    }]);

    let mut out = Map::new();
    out.insert(
        "/v1/repositories/{id}/kept-checks".into(),
        json!({
            "get": list_op,
            "post": op(
                "Persist a confirmed executed regression scenario as a repository kept check (maintainer)",
                Some(&create_in),
                201,
                &create_out,
                true,
                &[400, 401, 403, 404, 409, 422, 503],
            )
        }),
    );
    out.insert(
        "/v1/kept-checks/{check_id}/retire".into(),
        json!({
            "post": op(
                "Retire an active kept regression check with an audit reason (maintainer)",
                Some(&retire_in),
                200,
                &retire_out,
                true,
                &[400, 401, 403, 404, 409, 422, 503],
            )
        }),
    );
    out
}
