//! Pure configuration and scenario validation for typed HTTP, read-only SQL, and functional checks.

use std::collections::BTreeSet;

use crate::is_secret_path;

use super::helpers::{
    is_loopback_http, is_valid_header_name, path_matches_prefix, sql_lexical_read_only_check,
    validate_json_pointer, validate_relative_path,
};
use super::validate_browser::{validate_browser_policy, validate_browser_spec};
use super::{
    ApprovedSqlQuery, FunctionalCheckPolicy, FunctionalCheckSpec, HttpCheckPolicy, HttpCheckSpec,
    MAX_HTTP_REQUEST_BODY_BYTES, MAX_HTTP_RESPONSE_BODY_BYTES, MAX_SQL_ROWS_CEILING,
    MAX_TYPED_CHECKS_PER_PLAN, ReadOnlySqlCheckSpec, ReadOnlySqlPolicy, TypedCheckPlan,
    TypedCheckSpec, TypedChecksProfile,
};

const FORBIDDEN_SCENARIO_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
];

impl TypedChecksProfile {
    /// Validates the trusted profile policy and its static `checks`, returning `(sub_path, message)`.
    #[must_use]
    pub fn problems(&self, profile_timeout_seconds: u32) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let max_ms = profile_timeout_seconds.saturating_mul(1000);

        if self.http.is_none()
            && self.sql.is_none()
            && self.functional.is_none()
            && self.browser.is_none()
        {
            out.push((
                String::new(),
                "typed_checks must enable at least one of http, sql, functional, or browser".into(),
            ));
        }

        if let Some(http) = &self.http {
            validate_http_policy(http, max_ms, &mut out);
        }

        if let Some(sql) = &self.sql {
            validate_sql_policy(sql, max_ms, &mut out);
        }

        if let Some(functional) = &self.functional {
            validate_functional_policy(functional, max_ms, &mut out);
        }

        if let Some(browser) = &self.browser {
            validate_browser_policy(browser, max_ms, &mut out);
        }

        if !self.checks.is_empty() {
            let plan = TypedCheckPlan {
                schema_version: crate::SchemaVersion,
                checks: self.checks.clone(),
            };
            if let Err(errs) = self.validate_plan(&plan) {
                for (i, msg) in errs.into_iter().enumerate() {
                    out.push((format!("checks[{i}]"), msg));
                }
            }
        }

        out
    }

    /// Validates an entire [`TypedCheckPlan`] against this approved profile policy before any
    /// runner starts.
    ///
    /// # Errors
    /// Returns every refusal reason found in the plan.
    pub fn validate_plan(&self, plan: &TypedCheckPlan) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        if plan.checks.is_empty() {
            errors.push("typed check plan must contain at least one check".into());
        }

        if plan.checks.len() > MAX_TYPED_CHECKS_PER_PLAN {
            errors.push(format!(
                "typed check plan exceeds maximum of {MAX_TYPED_CHECKS_PER_PLAN} checks"
            ));
        }

        let mut seen_ids = BTreeSet::new();
        for (idx, check) in plan.checks.iter().enumerate() {
            let id = check.id();
            if id.trim().is_empty() || id.chars().any(char::is_control) {
                errors.push(format!(
                    "check[{idx}] id must be non-empty without control characters"
                ));
            } else if !seen_ids.insert(id) {
                errors.push(format!("duplicate check id `{id}`"));
            }

            match check {
                TypedCheckSpec::Http(spec) => {
                    validate_http_spec(spec, self.http.as_ref(), &mut errors);
                }
                TypedCheckSpec::ReadOnlySql(spec) => {
                    validate_sql_spec(spec, self.sql.as_ref(), &mut errors);
                }
                TypedCheckSpec::Functional(spec) => {
                    validate_functional_spec(spec, self.functional.as_ref(), &mut errors);
                }
                TypedCheckSpec::Browser(spec) => {
                    validate_browser_spec(spec, self.browser.as_ref(), &mut errors);
                }
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

fn validate_http_policy(http: &HttpCheckPolicy, max_ms: u32, out: &mut Vec<(String, String)>) {
    if let Some(base_url) = &http.base_url
        && !is_loopback_http(base_url)
    {
        out.push((
            "http.base_url".into(),
            "must be a loopback http:// URL without userinfo (external destinations are forbidden)"
                .into(),
        ));
    }

    if http.allowed_methods.is_empty() {
        out.push((
            "http.allowed_methods".into(),
            "must allow at least one HTTP method".into(),
        ));
    }

    if http.allowed_path_prefixes.is_empty() {
        out.push((
            "http.allowed_path_prefixes".into(),
            "must allow at least one relative path prefix starting with `/`".into(),
        ));
    }

    for (i, prefix) in http.allowed_path_prefixes.iter().enumerate() {
        if let Err(why) = validate_relative_path(prefix) {
            out.push((format!("http.allowed_path_prefixes[{i}]"), why));
        }
    }

    for (i, header) in http.allowed_request_headers.iter().enumerate() {
        if !is_valid_header_name(header) {
            out.push((
                format!("http.allowed_request_headers[{i}]"),
                "must be a valid HTTP header token".into(),
            ));
        }
    }

    if http.max_request_body_bytes == 0 || http.max_request_body_bytes > MAX_HTTP_REQUEST_BODY_BYTES
    {
        out.push((
            "http.max_request_body_bytes".into(),
            format!("must be between 1 and {MAX_HTTP_REQUEST_BODY_BYTES}"),
        ));
    }

    if http.max_response_body_bytes == 0
        || http.max_response_body_bytes > MAX_HTTP_RESPONSE_BODY_BYTES
    {
        out.push((
            "http.max_response_body_bytes".into(),
            format!("must be between 1 and {MAX_HTTP_RESPONSE_BODY_BYTES}"),
        ));
    }

    if http.timeout_ms == 0 || (max_ms > 0 && http.timeout_ms > max_ms) {
        out.push((
            "http.timeout_ms".into(),
            "must be > 0 and within profile timeout_seconds".into(),
        ));
    }
}

fn validate_sql_policy(sql: &ReadOnlySqlPolicy, max_ms: u32, out: &mut Vec<(String, String)>) {
    if let Some(path) = &sql.database_path
        && is_secret_path(path.as_str())
    {
        out.push((
            "sql.database_path".into(),
            "cannot reference a secret-classified path".into(),
        ));
    }

    if sql.queries.is_empty() {
        out.push((
            "sql.queries".into(),
            "must define at least one approved read-only query".into(),
        ));
    }

    if sql.max_rows == 0 || sql.max_rows > MAX_SQL_ROWS_CEILING {
        out.push((
            "sql.max_rows".into(),
            format!("must be between 1 and {MAX_SQL_ROWS_CEILING}"),
        ));
    }

    if sql.timeout_ms == 0 || (max_ms > 0 && sql.timeout_ms > max_ms) {
        out.push((
            "sql.timeout_ms".into(),
            "must be > 0 and within profile timeout_seconds".into(),
        ));
    }

    for (query_id, query) in &sql.queries {
        validate_approved_query(query_id, query, sql.max_rows, out);
    }
}

fn validate_approved_query(
    query_id: &str,
    query: &ApprovedSqlQuery,
    policy_max_rows: u32,
    out: &mut Vec<(String, String)>,
) {
    if query_id.trim().is_empty() || query_id.chars().any(char::is_control) {
        out.push((
            format!("sql.queries.{query_id}"),
            "query_id must be non-empty without control characters".into(),
        ));
    }

    if let Err(why) = sql_lexical_read_only_check(&query.sql) {
        out.push((format!("sql.queries.{query_id}.sql"), why));
    }

    if let Some(limit) = query.max_rows
        && (limit == 0 || limit > policy_max_rows || limit > MAX_SQL_ROWS_CEILING)
    {
        out.push((
            format!("sql.queries.{query_id}.max_rows"),
            format!("must be between 1 and {policy_max_rows}"),
        ));
    }
}

fn validate_functional_policy(
    functional: &FunctionalCheckPolicy,
    max_ms: u32,
    out: &mut Vec<(String, String)>,
) {
    if functional.actions.is_empty() {
        out.push((
            "functional.actions".into(),
            "must define at least one approved fixture action".into(),
        ));
    }

    if functional.timeout_ms == 0 || (max_ms > 0 && functional.timeout_ms > max_ms) {
        out.push((
            "functional.timeout_ms".into(),
            "must be > 0 and within profile timeout_seconds".into(),
        ));
    }

    for action_id in functional.actions.keys() {
        if action_id.trim().is_empty() || action_id.chars().any(char::is_control) {
            out.push((
                format!("functional.actions.{action_id}"),
                "action_id must be non-empty without control characters".into(),
            ));
        }
    }
}

fn validate_http_spec(
    spec: &HttpCheckSpec,
    policy: Option<&HttpCheckPolicy>,
    errors: &mut Vec<String>,
) {
    let Some(policy) = policy else {
        errors.push(format!(
            "check `{}`: HTTP checks are not enabled on this profile",
            spec.id
        ));
        return;
    };
    if !policy.allowed_methods.contains(&spec.method) {
        errors.push(format!(
            "check `{}`: HTTP method `{}` is not allowed by this profile",
            spec.id,
            spec.method.as_str()
        ));
    }

    if let Err(why) = validate_relative_path(&spec.path) {
        errors.push(format!("check `{}`: {why}", spec.id));
    } else if !policy
        .allowed_path_prefixes
        .iter()
        .any(|prefix| path_matches_prefix(&spec.path, prefix))
    {
        errors.push(format!(
            "check `{}`: HTTP path `{}` is outside allowed_path_prefixes",
            spec.id, spec.path
        ));
    }

    let allowed_headers: BTreeSet<String> = policy
        .allowed_request_headers
        .iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    for (k, v) in &spec.headers {
        let lower = k.to_ascii_lowercase();
        if !is_valid_header_name(k) || v.chars().any(|c| c == '\r' || c == '\n' || c == '\0') {
            errors.push(format!("check `{}`: invalid header `{k}`", spec.id));
            continue;
        }

        if FORBIDDEN_SCENARIO_HEADERS.contains(&lower.as_str()) {
            errors.push(format!(
                "check `{}`: credential-bearing header `{k}` is forbidden in scenarios",
                spec.id
            ));
            continue;
        }

        if !allowed_headers.contains(&lower) {
            errors.push(format!(
                "check `{}`: header `{k}` is not in allowed_request_headers",
                spec.id
            ));
        }
    }

    for (k, v) in &spec.query {
        if k.trim().is_empty() || k.chars().any(char::is_control) || v.chars().any(char::is_control)
        {
            errors.push(format!(
                "check `{}`: invalid query parameter `{k}`",
                spec.id
            ));
        }
    }

    if let Some(body) = &spec.body {
        let len = serde_json::to_vec(body).map_or(usize::MAX, |b| b.len());
        if len > policy.max_request_body_bytes {
            errors.push(format!(
                "check `{}`: request body ({len} bytes) exceeds max_request_body_bytes ({})",
                spec.id, policy.max_request_body_bytes
            ));
        }
    }

    for h in &spec.extract_headers {
        if !is_valid_header_name(h) {
            errors.push(format!(
                "check `{}`: invalid extract_headers entry `{h}`",
                spec.id
            ));
        }
    }

    for (name, pointer) in &spec.extract_json {
        if name.trim().is_empty() || name.chars().any(char::is_control) {
            errors.push(format!(
                "check `{}`: invalid extract_json scalar name `{name}`",
                spec.id
            ));
        }

        if let Err(why) = validate_json_pointer(pointer) {
            errors.push(format!(
                "check `{}`: extract_json `{name}` pointer `{pointer}`: {why}",
                spec.id
            ));
        }
    }
}

fn validate_sql_spec(
    spec: &ReadOnlySqlCheckSpec,
    policy: Option<&ReadOnlySqlPolicy>,
    errors: &mut Vec<String>,
) {
    let Some(policy) = policy else {
        errors.push(format!(
            "check `{}`: read-only SQL checks are not enabled on this profile",
            spec.id
        ));
        return;
    };
    let Some(query) = policy.queries.get(&spec.query_id) else {
        errors.push(format!(
            "check `{}`: query_id `{}` is not an approved read-only query",
            spec.id, spec.query_id
        ));
        return;
    };

    for (name, expected_type) in &query.params {
        match spec.params.get(name) {
            None => errors.push(format!(
                "check `{}`: missing required SQL parameter `{name}` for query `{}`",
                spec.id, spec.query_id
            )),
            Some(val) if !expected_type.matches(val) => errors.push(format!(
                "check `{}`: SQL parameter `{name}` has wrong type (expected {expected_type:?})",
                spec.id
            )),
            Some(_) => {}
        }
    }
    for name in spec.params.keys() {
        if !query.params.contains_key(name) {
            errors.push(format!(
                "check `{}`: undeclared SQL parameter `{name}` for query `{}`",
                spec.id, spec.query_id
            ));
        }
    }

    let ceiling = query
        .max_rows
        .unwrap_or(policy.max_rows)
        .min(policy.max_rows);
    if let Some(limit) = spec.max_rows
        && (limit == 0 || limit > ceiling)
    {
        errors.push(format!(
            "check `{}`: max_rows ({limit}) must be between 1 and {ceiling}",
            spec.id
        ));
    }
}

fn validate_functional_spec(
    spec: &FunctionalCheckSpec,
    policy: Option<&FunctionalCheckPolicy>,
    errors: &mut Vec<String>,
) {
    let Some(policy) = policy else {
        errors.push(format!(
            "check `{}`: functional checks are not enabled on this profile",
            spec.id
        ));
        return;
    };
    let Some(action) = policy.actions.get(&spec.action_id) else {
        errors.push(format!(
            "check `{}`: action_id `{}` is not an approved fixture action",
            spec.id, spec.action_id
        ));
        return;
    };

    for (name, expected_type) in &action.inputs {
        match spec.inputs.get(name) {
            None => errors.push(format!(
                "check `{}`: missing required input `{name}` for action `{}`",
                spec.id, spec.action_id
            )),
            Some(val) if !expected_type.matches(val) => errors.push(format!(
                "check `{}`: input `{name}` has wrong type (expected {expected_type:?})",
                spec.id
            )),
            Some(_) => {}
        }
    }
    for name in spec.inputs.keys() {
        if !action.inputs.contains_key(name) {
            errors.push(format!(
                "check `{}`: undeclared input `{name}` for action `{}`",
                spec.id, spec.action_id
            ));
        }
    }
}
