//! Loopback-only bounded HTTP check executor (`#369`).

use std::collections::BTreeMap;
use std::time::Duration;

use reqwest::Method;
use reqwest::redirect::Policy;
use serde_json::Value;
use sych_core::Redactor;
use sych_core::runtime_obs::{ObservedEvent, ScalarValue, ScenarioObservation};
use sych_core::typed_checks::{
    HttpCheckPolicy, HttpCheckSpec, HttpMethod, TypedCheckGap, TypedCheckGapCode,
};
use tokio::time::{Instant, timeout_at};
use url::{Host, Url};

use super::clean_text;

/// Executes one validated HTTP check against a loopback-only fixture URL.
///
/// # Errors
/// Returns an explicit [`TypedCheckGap`] on refusal, timeout, unreachable host, truncated body,
/// invalid JSON, or missing extracted JSON pointer field.
pub async fn execute_http_check(
    base_url: Option<&str>,
    spec: &HttpCheckSpec,
    policy: &HttpCheckPolicy,
    redactor: &Redactor,
) -> Result<ScenarioObservation, TypedCheckGap> {
    let gap = |code: TypedCheckGapCode, detail: String| TypedCheckGap {
        check_id: spec.id.clone(),
        code,
        detail,
    };
    let raw_base = base_url.ok_or_else(|| {
        gap(
            TypedCheckGapCode::UnreachableFixture,
            "no loopback HTTP fixture base_url is available".into(),
        )
    })?;
    let url =
        build_loopback_url(raw_base, spec).map_err(|why| gap(TypedCheckGapCode::Refused, why))?;
    let timeout_dur = Duration::from_millis(u64::from(policy.timeout_ms));
    let deadline = Instant::now() + timeout_dur;
    let mut resp = send_http_request(url, spec, policy, timeout_dur, deadline).await?;

    let status = i64::from(resp.status().as_u16());
    let mut scalars = BTreeMap::new();
    scalars.insert("http.status".into(), ScalarValue::Integer(status));
    extract_headers(&resp, spec, redactor, &mut scalars)?;

    let body_bytes = read_bounded_body(&mut resp, spec, policy, deadline).await?;
    extract_json_fields(&body_bytes, spec, redactor, &mut scalars)?;

    let mut ev_attrs = BTreeMap::new();
    ev_attrs.insert(
        "method".into(),
        ScalarValue::Text(spec.method.as_str().into()),
    );
    ev_attrs.insert(
        "path".into(),
        ScalarValue::Text(clean_text(redactor, "path", &spec.path)),
    );
    ev_attrs.insert("status".into(), ScalarValue::Integer(status));
    Ok(ScenarioObservation {
        id: spec.id.clone(),
        scalars,
        events: vec![ObservedEvent {
            name: "http_response".into(),
            attributes: ev_attrs,
        }],
        exit_code: Some(0),
        truncated: false,
        truncation_notes: Vec::new(),
    })
}

async fn send_http_request(
    url: Url,
    spec: &HttpCheckSpec,
    policy: &HttpCheckPolicy,
    timeout_dur: Duration,
    deadline: Instant,
) -> Result<reqwest::Response, TypedCheckGap> {
    let gap = |code: TypedCheckGapCode, detail: String| TypedCheckGap {
        check_id: spec.id.clone(),
        code,
        detail,
    };
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(timeout_dur)
        .build()
        .map_err(|e| gap(TypedCheckGapCode::UnreachableFixture, e.to_string()))?;

    let method = match spec.method {
        HttpMethod::Get => Method::GET,
        HttpMethod::Head => Method::HEAD,
        HttpMethod::Post => Method::POST,
        HttpMethod::Put => Method::PUT,
        HttpMethod::Patch => Method::PATCH,
        HttpMethod::Delete => Method::DELETE,
    };
    let mut builder = client.request(method, url);
    for (k, v) in &spec.headers {
        builder = builder.header(k.as_str(), v.as_str());
    }
    if let Some(body) = &spec.body {
        let encoded = serde_json::to_vec(body).map_err(|e| {
            gap(
                TypedCheckGapCode::Refused,
                format!("invalid request JSON: {e}"),
            )
        })?;
        if encoded.len() > policy.max_request_body_bytes {
            return Err(gap(
                TypedCheckGapCode::Refused,
                format!(
                    "request body exceeds {} bytes",
                    policy.max_request_body_bytes
                ),
            ));
        }

        builder = builder
            .header("content-type", "application/json")
            .body(encoded);
    }

    match timeout_at(deadline, builder.send()).await {
        Ok(Ok(r)) => Ok(r),
        Ok(Err(e)) if e.is_timeout() => Err(gap(
            TypedCheckGapCode::Timeout,
            format!("HTTP timeout: {e}"),
        )),
        Ok(Err(e)) => Err(gap(
            TypedCheckGapCode::UnreachableFixture,
            format!("HTTP request failed: {e}"),
        )),
        Err(_) => Err(gap(
            TypedCheckGapCode::Timeout,
            format!("HTTP check exceeded {} ms", policy.timeout_ms),
        )),
    }
}

fn extract_headers(
    resp: &reqwest::Response,
    spec: &HttpCheckSpec,
    redactor: &Redactor,
    scalars: &mut BTreeMap<String, ScalarValue>,
) -> Result<(), TypedCheckGap> {
    for header_name in &spec.extract_headers {
        let key = header_name.to_ascii_lowercase();
        let val = resp.headers().get(&key).ok_or_else(|| TypedCheckGap {
            check_id: spec.id.clone(),
            code: TypedCheckGapCode::IncompleteResponse,
            detail: format!("response header `{header_name}` was missing"),
        })?;
        let text = val.to_str().map_err(|_| TypedCheckGap {
            check_id: spec.id.clone(),
            code: TypedCheckGapCode::IncompleteResponse,
            detail: format!("response header `{header_name}` was non-UTF-8"),
        })?;
        scalars.insert(
            format!("header.{key}"),
            ScalarValue::Text(clean_text(redactor, &key, text)),
        );
    }
    Ok(())
}

async fn read_bounded_body(
    resp: &mut reqwest::Response,
    spec: &HttpCheckSpec,
    policy: &HttpCheckPolicy,
    deadline: Instant,
) -> Result<Vec<u8>, TypedCheckGap> {
    let mut body_bytes = Vec::new();
    while let Some(chunk) = timeout_at(deadline, resp.chunk())
        .await
        .map_err(|_| TypedCheckGap {
            check_id: spec.id.clone(),
            code: TypedCheckGapCode::Timeout,
            detail: format!("reading HTTP body exceeded {} ms", policy.timeout_ms),
        })?
        .map_err(|e| TypedCheckGap {
            check_id: spec.id.clone(),
            code: TypedCheckGapCode::IncompleteResponse,
            detail: format!("HTTP body read failed: {e}"),
        })?
    {
        if body_bytes.len().saturating_add(chunk.len()) > policy.max_response_body_bytes {
            return Err(TypedCheckGap {
                check_id: spec.id.clone(),
                code: TypedCheckGapCode::TruncatedOutput,
                detail: format!(
                    "HTTP response exceeded max_response_body_bytes ({})",
                    policy.max_response_body_bytes
                ),
            });
        }

        body_bytes.extend_from_slice(&chunk);
    }
    Ok(body_bytes)
}

fn extract_json_fields(
    body_bytes: &[u8],
    spec: &HttpCheckSpec,
    redactor: &Redactor,
    scalars: &mut BTreeMap<String, ScalarValue>,
) -> Result<(), TypedCheckGap> {
    if spec.extract_json.is_empty() {
        return Ok(());
    }

    let json: Value = serde_json::from_slice(body_bytes).map_err(|e| TypedCheckGap {
        check_id: spec.id.clone(),
        code: TypedCheckGapCode::IncompleteResponse,
        detail: format!("expected JSON response body: {e}"),
    })?;
    for (scalar_name, pointer) in &spec.extract_json {
        let found = json.pointer(pointer).ok_or_else(|| TypedCheckGap {
            check_id: spec.id.clone(),
            code: TypedCheckGapCode::MissingJsonField,
            detail: format!("JSON pointer `{pointer}` missing in response"),
        })?;
        let scalar = json_to_scalar(found, scalar_name, redactor).map_err(|why| TypedCheckGap {
            check_id: spec.id.clone(),
            code: TypedCheckGapCode::InvalidResult,
            detail: format!("JSON pointer `{pointer}`: {why}"),
        })?;
        scalars.insert(scalar_name.clone(), scalar);
    }
    Ok(())
}

fn build_loopback_url(raw: &str, spec: &HttpCheckSpec) -> Result<Url, String> {
    let mut url = Url::parse(raw).map_err(|e| format!("invalid base_url: {e}"))?;
    if url.scheme() != "http" || !url.username().is_empty() || url.password().is_some() {
        return Err("base_url must be a loopback http:// URL without userinfo".into());
    }

    let is_loopback = match url.host() {
        Some(Host::Domain(d)) => d == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    if !is_loopback {
        return Err("external HTTP targets are forbidden; only loopback hosts are allowed".into());
    }

    let base_prefix = url.path().trim_end_matches('/').to_owned();
    let full_path = format!("{base_prefix}{}", spec.path);
    url.set_path(&full_path);
    if !spec.query.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (k, v) in &spec.query {
            pairs.append_pair(k, v);
        }
    }

    Ok(url)
}

fn json_to_scalar(val: &Value, field: &str, redactor: &Redactor) -> Result<ScalarValue, String> {
    match val {
        Value::Null => Ok(ScalarValue::Null),
        Value::Bool(b) => Ok(ScalarValue::Bool(*b)),
        Value::Number(n) => Ok(n
            .as_i64()
            .map_or_else(|| ScalarValue::Decimal(n.to_string()), ScalarValue::Integer)),
        Value::String(s) => Ok(ScalarValue::Text(clean_text(redactor, field, s))),
        Value::Array(_) | Value::Object(_) => {
            Err("JSON pointer resolved to a non-scalar value; point to a scalar leaf field".into())
        }
    }
}
