//! What GitHub and GitLab targets of a local review share: the resolved change, its intent, URL
//! segment parsing and encoding, origin validation, a read-only API client, and reading a
//! host-scoped token from a CLI.

use std::fmt::Write as _;
use std::io::Read;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue, LINK};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, Response};
use serde_json::Value;
use sych_core::PullRequestStatus;
use sych_core::scm::{ScmCall, ScmError, ScmErrorKind, map_status};
use url::Url;

use crate::github::Secret;

const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RAW_BODY_CHARS: usize = 32_768;
const CLI_TOKEN_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CLI_TOKEN_BYTES: u64 = 4096;

/// A pull request, merge request, branch or comparison resolved to pinned commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteChange {
    /// Canonical `owner/repo` or `group/subgroup/project`.
    pub full_name: String,
    pub base_sha: String,
    pub head_sha: String,
    pub diff_base_sha: Option<String>,
    pub base_ref: Option<String>,
    pub head_ref: Option<String>,
    pub fork: bool,
    /// Pull request number or merge request IID.
    pub pull_number: Option<u64>,
    pub pull_status: Option<PullRequestStatus>,
    pub intent: Option<String>,
    /// Numeric provider project ID when available (GitLab REST v4).
    pub project_id: Option<u64>,
}

pub(crate) fn is_valid_oid(sha: &str) -> bool {
    sha.len() >= 40 && sha.chars().all(|c| c.is_ascii_hexdigit())
}

/// Title and body of a pull or merge request as the change's description; the body is bounded
/// before it is redacted and cut to the intent limit downstream.
pub(crate) fn change_intent(title: &str, body: Option<&str>) -> Option<String> {
    let title = title.trim();
    let bounded_body: String = body
        .unwrap_or_default()
        .chars()
        .take(MAX_RAW_BODY_CHARS)
        .collect();
    let body = bounded_body.trim();
    match (title.is_empty(), body.is_empty()) {
        (true, true) => None,
        (false, true) => Some(title.to_owned()),
        (true, false) => Some(body.to_owned()),
        (false, false) => Some(format!("{title}\n\n{body}")),
    }
}

pub(crate) fn valid_repo_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !matches!(segment, "." | "..")
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(crate) fn encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

pub(crate) fn decode_percent(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = bytes
                .get(i + 1)
                .and_then(|b| char::from(*b).to_digit(16))
                .ok_or_else(|| "malformed percent-encoding in target URL".to_owned())?;
            let lo = bytes
                .get(i + 2)
                .and_then(|b| char::from(*b).to_digit(16))
                .ok_or_else(|| "malformed percent-encoding in target URL".to_owned())?;
            let decoded = u8::try_from((hi << 4) | lo).expect("two hex nibbles always fit into u8");
            out.push(decoded);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).map_err(|_| "target URL path is not UTF-8".to_owned())?;
    if decoded.chars().any(char::is_control) {
        return Err("target URL must not contain control characters".into());
    }

    Ok(decoded)
}

pub(crate) fn decode_ref_segments(tail: &str) -> Result<String, String> {
    if tail.is_empty() {
        return Err("missing ref in target URL".into());
    }

    let mut parts = Vec::new();
    for raw_seg in tail.split('/') {
        if raw_seg.is_empty() {
            return Err("empty path segment in target URL".into());
        }

        let seg = decode_percent(raw_seg)?;
        if seg.is_empty() || matches!(seg.as_str(), "." | "..") {
            return Err("invalid ref segment in target URL".into());
        }

        parts.push(seg);
    }
    Ok(parts.join("/"))
}

/// `A..B` (two-dot) or `A...B` (merge base) of a compare URL: `(base, head, two_dot)`.
pub(crate) fn split_compare(spec: &str) -> Result<(&str, &str, bool), String> {
    let Some((base, range)) = spec.split_once("..") else {
        return Err("compare URL must use A..B or A...B".into());
    };
    let (head, three_dot) = range
        .strip_prefix('.')
        .map_or((range, false), |h| (h, true));
    if base.is_empty() || head.is_empty() || head.starts_with('.') || head.contains("..") {
        return Err("compare URL must use A..B or A...B".into());
    }

    Ok((base, head, !three_dot))
}

pub(crate) fn parse_positive_u64(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    raw.parse::<u64>().ok().filter(|&n| n >= 1)
}

fn sanitize_connection(host: &str, port: Option<u16>) -> String {
    let raw = match port {
        Some(p) => format!("{host}_{p}"),
        None => host.to_owned(),
    };
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches('.');
    if trimmed.is_empty() {
        "remote".into()
    } else {
        trimmed.to_owned()
    }
}

pub(crate) struct Origin {
    /// Lowercase host without IPv6 brackets.
    pub host: String,
    pub http_port: Option<u16>,
    /// Filesystem-safe bucket name under `<data>/mirrors/`.
    pub connection: String,
    /// `scheme://host[:port]` without trailing slash.
    pub base_url: String,
}

/// The origin of a target URL: https, or plain http on a loopback host only; no credentials,
/// query or fragment.
pub(crate) fn parse_origin(parsed: &Url, provider: &str) -> Result<Origin, String> {
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("target URL must not contain credentials".into());
    }

    if parsed.query().is_some() {
        return Err("target URL must not contain query parameters".into());
    }

    if parsed.fragment().is_some() {
        return Err("target URL must not contain a URL fragment".into());
    }

    let host_raw = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "target URL has no host".to_owned())?
        .to_ascii_lowercase();
    match parsed.scheme() {
        "https" => {}
        "http"
            if matches!(
                host_raw.as_str(),
                "127.0.0.1" | "[::1]" | "::1" | "localhost" | "github.localhost"
            ) => {}
        "http" => return Err(format!("remote {provider} targets require https://")),
        _ => return Err("unsupported URL scheme for review target".into()),
    }

    let http_port = parsed.port();
    let base_url = match http_port {
        Some(p) => format!("{}://{host_raw}:{p}", parsed.scheme()),
        None => format!("{}://{host_raw}", parsed.scheme()),
    };
    let host = host_raw
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(&host_raw)
        .to_owned();
    let connection = sanitize_connection(&host, http_port);
    Ok(Origin {
        host,
        http_port,
        connection,
        base_url,
    })
}

/// A host name or URL (`GH_HOST`, `GITLAB_HOST`) as a lowercase host without brackets.
pub(crate) fn canonical_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }

    let host_part = if trimmed.contains("://") {
        Url::parse(trimmed).ok()?.host_str()?.to_owned()
    } else {
        trimmed.trim_end_matches('/').to_owned()
    };
    let unbracketed = host_part
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&host_part);
    if unbracketed.is_empty() || unbracketed.contains('/') {
        return None;
    }

    Some(unbracketed.to_ascii_lowercase())
}

/// The token a provider CLI (`gh`, `glab`) prints: no prompt, no stdin, a bounded read and a
/// 5 s deadline; `None` when the CLI is missing, fails or prints nothing usable.
pub(crate) fn cli_token(mut cmd: Command) -> Option<Secret> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.take(MAX_CLI_TOKEN_BYTES).read_to_end(&mut buf);
        buf
    });

    let started = Instant::now();
    let status = loop {
        if started.elapsed() >= CLI_TOKEN_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return None;
        }

        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    };

    let bytes = reader.join().ok()?;
    if !status.success() {
        return None;
    }

    let text = String::from_utf8(bytes).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        None
    } else {
        Some(Secret::new(trimmed.to_owned()))
    }
}

/// A read-only JSON client of one provider's REST API: no redirects or proxies, a 30 s timeout,
/// the token as a sensitive bearer header, and the token scrubbed from every error.
pub(crate) struct ApiReader {
    http: Client,
    base: String,
    token: Option<Secret>,
    /// Lowercase provider name in error messages: `github`, `gitlab`.
    provider: &'static str,
    headers: &'static [(&'static str, &'static str)],
}

/// One JSON page returned by a read-only REST GET, with whether a `Link` header advertises
/// another page (`rel="next"`).
pub(crate) struct JsonPage {
    pub(crate) body: Value,
    pub(crate) has_next: bool,
}

fn has_next_link(headers: &HeaderMap) -> bool {
    headers
        .get_all(LINK)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|header| {
            header.split(',').any(|part| {
                part.split(';')
                    .skip(1)
                    .any(|param| param.trim().eq_ignore_ascii_case("rel=\"next\""))
            })
        })
}

impl ApiReader {
    pub(crate) fn new(
        api_base: &str,
        token: Option<Secret>,
        provider: &'static str,
        headers: &'static [(&'static str, &'static str)],
    ) -> Result<Self, ScmError> {
        let http = Client::builder()
            .timeout(HTTP_TIMEOUT)
            .redirect(Policy::none())
            .no_proxy()
            .user_agent(concat!("sych/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| ScmError::new(ScmErrorKind::Transient, format!("http client: {e}")))?;
        Ok(Self {
            http,
            base: api_base.trim_end_matches('/').to_owned(),
            token,
            provider,
            headers,
        })
    }

    pub(crate) fn token(&self) -> Option<&Secret> {
        self.token.as_ref()
    }

    fn scrub_err(&self, mut err: ScmError) -> ScmError {
        if let Some(secret) = &self.token
            && !secret.expose().is_empty()
        {
            err.message = err.message.replace(secret.expose(), "[REDACTED]");
        }

        err
    }

    async fn failure(&self, response: Response) -> ScmError {
        let status = response.status().as_u16();
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let retry_after = header("retry-after").and_then(|v| v.parse().ok());
        // GitHub names it `x-ratelimit-remaining`, GitLab `ratelimit-remaining`.
        let rate_limited = retry_after.is_some()
            || header("x-ratelimit-remaining").as_deref() == Some("0")
            || header("ratelimit-remaining").as_deref() == Some("0");
        let body: Value = response.json().await.unwrap_or(Value::Null);
        let message = body["message"]
            .as_str()
            .or_else(|| body["error"].as_str())
            .unwrap_or("no message");
        self.scrub_err(ScmError {
            kind: map_status(status, rate_limited, ScmCall::Read),
            message: format!("HTTP {status}: {message}"),
            retry_after_seconds: retry_after,
        })
    }

    /// `GET {api_base}{path}`; `path` starts with `/` and carries its own encoding.
    pub(crate) async fn get_page(&self, path: &str) -> Result<JsonPage, ScmError> {
        let mut req = self
            .http
            .request(Method::GET, format!("{}{path}", self.base));
        for (name, value) in self.headers {
            req = req.header(*name, *value);
        }

        if let Some(token) = &self.token {
            let mut auth =
                HeaderValue::from_str(&format!("Bearer {}", token.expose())).map_err(|_| {
                    ScmError::new(
                        ScmErrorKind::Unauthorized,
                        format!("invalid {} token", self.provider),
                    )
                })?;
            auth.set_sensitive(true);
            req = req.header(AUTHORIZATION, auth);
        }

        let response = req.send().await.map_err(|e| {
            self.scrub_err(ScmError::new(
                ScmErrorKind::Transient,
                format!("{} request: {e}", self.provider),
            ))
        })?;
        if !response.status().is_success() {
            return Err(self.failure(response).await);
        }

        let has_next = has_next_link(response.headers());
        let body = response.json().await.map_err(|e| {
            self.scrub_err(ScmError::new(
                ScmErrorKind::Transient,
                format!("{} reply: {e}", self.provider),
            ))
        })?;
        Ok(JsonPage { body, has_next })
    }

    /// `GET {api_base}{path}`; `path` starts with `/` and carries its own encoding.
    pub(crate) async fn get(&self, path: &str) -> Result<Value, ScmError> {
        self.get_page(path).await.map(|page| page.body)
    }
}
