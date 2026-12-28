//! `/v1/schema` DTOs and `OpenAPI` paths for stateless database and application schema checks.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::SchemaVersion;
use crate::db_schema::{
    DbModelManifest, DbSchemaConfig, DbSchemaReport, DbSchemaRuleInfo, DbSchemaSnapshot,
};

use super::component;

/// `GET /v1/schema/rules`: catalogue of built-in database and application schema linter rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SchemaRulesResponse {
    pub rules: Vec<DbSchemaRuleInfo>,
}

/// `POST /v1/schema/check`: evaluate a database schema snapshot against structural rules
/// and an optional application model manifest; stateless, never connects to a live database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SchemaCheckRequest {
    #[serde(default)]
    pub schema_version: SchemaVersion,
    pub snapshot: DbSchemaSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<DbModelManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<DbSchemaConfig>,
}

pub(super) fn paths(
    c: &mut Map<String, Value>,
    op: &impl Fn(&str, Option<&Value>, u16, &Value, bool, &[u16]) -> Value,
) -> Map<String, Value> {
    let rules = component::<SchemaRulesResponse>(c, "SchemaRulesResponse");
    let check_req = component::<SchemaCheckRequest>(c, "SchemaCheckRequest");
    let report = component::<DbSchemaReport>(c, "DbSchemaReport");
    let mut paths = Map::new();
    paths.insert(
        "/v1/schema/rules".into(),
        json!({"get": op("Built-in database and application schema linter rules", None, 200, &rules, false, &[401, 403, 503])}),
    );
    paths.insert(
        "/v1/schema/check".into(),
        json!({"post": op("Evaluate a database schema snapshot against structural rules and an optional model manifest; stateless", Some(&check_req), 200, &report, false, &[400, 401, 403, 413, 503])}),
    );
    paths
}
