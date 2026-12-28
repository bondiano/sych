//! Closed, versioned contract for typed HTTP, read-only SQL, and functional checks inside
//! approved execution profiles (`#369`).
//!
//! All check specifications are pure data validated against the trusted server profile policy
//! before any isolated runner starts. Scenarios can never carry raw shell commands, free-form
//! SQL, external destinations, or credentials.

mod browser;
mod helpers;
#[cfg(test)]
mod tests;
mod validate;
mod validate_browser;

use std::collections::BTreeMap;
use std::ops::Not;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::runtime_obs::ScalarValue;
use crate::{RepoPath, SchemaVersion};

pub use browser::{
    BrowserCheckPolicy, BrowserCheckSpec, BrowserElementState, BrowserStep, BrowserViewport,
    DEFAULT_BROWSER_LOCALE, DEFAULT_BROWSER_MAX_ARTIFACT_BYTES, DEFAULT_BROWSER_MAX_OUTPUT_BYTES,
    DEFAULT_BROWSER_MAX_STEPS, DEFAULT_BROWSER_TIMEOUT_MS, DEFAULT_BROWSER_TIMEZONE,
    DEFAULT_BROWSER_VIEWPORT_HEIGHT, DEFAULT_BROWSER_VIEWPORT_WIDTH,
    MAX_BROWSER_ARTIFACT_BYTES_CEILING, MAX_BROWSER_OUTPUT_BYTES_CEILING,
    MAX_BROWSER_STEPS_CEILING, MAX_BROWSER_VIEWPORT_DIM, MIN_BROWSER_VIEWPORT_DIM,
};
pub use helpers::{origin_matches_allowed, validate_browser_origin, validate_json_pointer};

/// Maximum number of typed checks allowed in a single scenario plan.
pub const MAX_TYPED_CHECKS_PER_PLAN: usize = 64;
/// Default maximum serialized HTTP request body size (64 KiB).
pub const DEFAULT_HTTP_MAX_REQUEST_BODY_BYTES: usize = 65_536;
/// Hard ceiling for configured HTTP request body size (256 KiB).
pub const MAX_HTTP_REQUEST_BODY_BYTES: usize = 262_144;
/// Default maximum HTTP response body size read by a check (256 KiB).
pub const DEFAULT_HTTP_MAX_RESPONSE_BODY_BYTES: usize = 262_144;
/// Hard ceiling for configured HTTP response body size (1 MiB).
pub const MAX_HTTP_RESPONSE_BODY_BYTES: usize = 1_048_576;
/// Default row cap for read-only SQL observations.
pub const DEFAULT_SQL_MAX_ROWS: u32 = 64;
/// Hard row ceiling for read-only SQL observations.
pub const MAX_SQL_ROWS_CEILING: u32 = 256;
/// Default per-check execution timeout in milliseconds (10 seconds).
pub const DEFAULT_CHECK_TIMEOUT_MS: u32 = 10_000;

const fn default_http_max_request_body_bytes() -> usize {
    DEFAULT_HTTP_MAX_REQUEST_BODY_BYTES
}

const fn default_http_max_response_body_bytes() -> usize {
    DEFAULT_HTTP_MAX_RESPONSE_BODY_BYTES
}

const fn default_sql_max_rows() -> u32 {
    DEFAULT_SQL_MAX_ROWS
}

const fn default_check_timeout_ms() -> u32 {
    DEFAULT_CHECK_TIMEOUT_MS
}

/// Closed set of HTTP methods permitted for typed HTTP checks.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HttpMethod {
    Get,
    Head,
    Post,
    Put,
    Patch,
    Delete,
}

impl HttpMethod {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Head => "HEAD",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }
}

/// Typed scalar kind for validating SQL bind parameters and functional check inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScalarType {
    Null,
    Bool,
    Integer,
    Decimal,
    Text,
}

impl ScalarType {
    /// Returns whether `value` matches this declared scalar type.
    #[must_use]
    pub const fn matches(self, value: &ScalarValue) -> bool {
        matches!(
            (self, value),
            (Self::Null, ScalarValue::Null)
                | (Self::Bool, ScalarValue::Bool(_))
                | (Self::Integer, ScalarValue::Integer(_))
                | (Self::Decimal, ScalarValue::Decimal(_))
                | (Self::Text, ScalarValue::Text(_))
        )
    }
}

/// Bounded HTTP request and structured observation extractor against an approved loopback fixture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HttpCheckSpec {
    /// Stable observation ID emitted into `ScenarioObservation.id`.
    pub id: String,
    pub method: HttpMethod,
    /// Relative route starting with `/` (never a full URL, host, userinfo, or `..` traversal).
    pub path: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub query: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
    /// Explicitly allowlisted response headers to emit as `header.<lowercase-name>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extract_headers: Vec<String>,
    /// Output scalar name -> RFC 6901 JSON Pointer (`/field/sub`) extracted from a JSON response.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extract_json: BTreeMap<String, String>,
}

/// Read-only parameterized SQL observation referencing an admin-approved query ID (never raw SQL).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadOnlySqlCheckSpec {
    /// Stable observation ID emitted into `ScenarioObservation.id`.
    pub id: String,
    /// Identifier of a pre-approved parameterized read-only query in `ReadOnlySqlPolicy.queries`.
    pub query_id: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, ScalarValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rows: Option<u32>,
}

/// Named functional fixture action with typed inputs and ordered event trace expectations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FunctionalCheckSpec {
    /// Stable observation ID emitted into `ScenarioObservation.id`.
    pub id: String,
    /// Identifier of a pre-approved fixture action in `FunctionalCheckPolicy.actions`.
    pub action_id: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, ScalarValue>,
    /// Optional ordered event names expected to appear in the action's event trace.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected_events: Vec<String>,
}

/// One machine-checkable runtime check inside a [`TypedCheckPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TypedCheckSpec {
    Http(HttpCheckSpec),
    ReadOnlySql(ReadOnlySqlCheckSpec),
    Functional(FunctionalCheckSpec),
    Browser(BrowserCheckSpec),
}

impl TypedCheckSpec {
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Http(h) => &h.id,
            Self::ReadOnlySql(s) => &s.id,
            Self::Functional(f) => &f.id,
            Self::Browser(b) => &b.id,
        }
    }
}

/// Ordered sequence of typed checks executed inside one clean isolated round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TypedCheckPlan {
    pub schema_version: SchemaVersion,
    pub checks: Vec<TypedCheckSpec>,
}

/// Trusted server policy bounding HTTP checks inside an execution profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HttpCheckPolicy {
    /// Optional loopback-only base URL (`http://127.0.0.1:<port>` or `http://localhost:<port>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    pub allowed_methods: Vec<HttpMethod>,
    pub allowed_path_prefixes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_request_headers: Vec<String>,
    #[serde(default = "default_http_max_request_body_bytes")]
    pub max_request_body_bytes: usize,
    #[serde(default = "default_http_max_response_body_bytes")]
    pub max_response_body_bytes: usize,
    #[serde(default = "default_check_timeout_ms")]
    pub timeout_ms: u32,
}

/// Admin-approved read-only parameterized SQL query registered on an execution profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovedSqlQuery {
    /// Single read-only `SELECT`/`WITH` query; single-param queries may use `?`/`?1`, multi-param queries must use named `:param` placeholders.
    pub sql: String,
    /// Parameter declarations validated before execution against the SQL placeholders.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, ScalarType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rows: Option<u32>,
}

/// Trusted server policy bounding read-only SQL checks inside an execution profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadOnlySqlPolicy {
    /// Optional workspace-relative path to a disposable SQLite fixture database.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_path: Option<RepoPath>,
    pub queries: BTreeMap<String, ApprovedSqlQuery>,
    #[serde(default = "default_sql_max_rows")]
    pub max_rows: u32,
    #[serde(default = "default_check_timeout_ms")]
    pub timeout_ms: u32,
}

/// Admin-approved functional fixture action registered on an execution profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovedFunctionalAction {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, ScalarType>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected_events: Vec<String>,
}

/// Trusted server policy bounding functional checks inside an execution profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FunctionalCheckPolicy {
    pub actions: BTreeMap<String, ApprovedFunctionalAction>,
    #[serde(default = "default_check_timeout_ms")]
    pub timeout_ms: u32,
}

/// Opt-in typed checks configuration attached to an approved [`crate::config::ExecutionProfile`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct TypedChecksProfile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<HttpCheckPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sql: Option<ReadOnlySqlPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub functional: Option<FunctionalCheckPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<BrowserCheckPolicy>,
    /// Static typed checks executed whenever this profile runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<TypedCheckSpec>,
    /// Opt-in flag permitting the `#370` head-blind oracle to derive scenarios against this contract.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub derive_expectations: bool,
}

impl TypedChecksProfile {
    /// Builds a [`TypedCheckPlan`] from the static `checks` configured on this profile, if non-empty.
    #[must_use]
    pub fn static_plan(&self) -> Option<TypedCheckPlan> {
        (!self.checks.is_empty()).then(|| TypedCheckPlan {
            schema_version: SchemaVersion,
            checks: self.checks.clone(),
        })
    }
}

/// Machine-readable reason a typed check could not produce a complete observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TypedCheckGapCode {
    Refused,
    UnreachableFixture,
    Timeout,
    IncompleteResponse,
    MissingJsonField,
    MissingEventTrace,
    SqlRejected,
    SqlError,
    TruncatedOutput,
    InvalidResult,
    BrowserUnavailable,
    OffOriginRedirect,
}

/// Explicit evidence gap emitted whenever a typed check fails, times out, or is missing data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TypedCheckGap {
    pub check_id: String,
    pub code: TypedCheckGapCode,
    pub detail: String,
}
