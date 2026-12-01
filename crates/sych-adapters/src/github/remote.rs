//! Direct read-only GitHub targets (`OWNER/REPO#N`, `/pull/N`, `/tree/BRANCH`, `/compare/A...B`)
//! without a GitHub App installation: credential resolution, URL parsing and read-only REST calls.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, thread};

use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, Response};
use serde_json::Value;
use sych_core::PullRequestStatus;
use sych_core::scm::{ScmCall, ScmError, ScmErrorKind, map_status};
use url::Url;

use super::Secret;
use target::{encode_compare_side, encode_segment};

mod target;

pub use target::{GithubTarget, GithubTargetKind, parse_github_target};

const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const GH_TOKEN_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_GH_TOKEN_BYTES: u64 = 4096;
const MAX_RAW_BODY_CHARS: usize = 32_768;
const API_VERSION: &str = "2022-11-28";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedGithubTarget {
    pub full_name: String,
    pub base_sha: String,
    pub head_sha: String,
    pub diff_base_sha: Option<String>,
    pub base_ref: Option<String>,
    pub head_ref: Option<String>,
    pub fork: bool,
    pub pull_number: Option<u64>,
    pub pull_status: Option<PullRequestStatus>,
    pub intent: Option<String>,
}

fn canonical_host(raw: &str) -> Option<String> {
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

fn is_default_github_host(norm_host: &str) -> bool {
    norm_host == "github.com"
        || norm_host == "github.localhost"
        || (norm_host.ends_with(".ghe.com")
            && norm_host.len() > ".ghe.com".len()
            && !norm_host.starts_with("api."))
}

fn resolve_env_token_with(
    host: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> Option<(&'static str, Secret)> {
    let norm_host = canonical_host(host)?;
    let gh_host = lookup("GH_HOST").and_then(|v| canonical_host(&v));
    let gh_host_matches = gh_host.as_deref() == Some(norm_host.as_str());
    let default_host = is_default_github_host(&norm_host);

    let candidates: &[&'static str] = match (default_host, gh_host_matches) {
        (true, false) => &["GH_TOKEN", "GITHUB_TOKEN"],
        (true, true) => &[
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GH_ENTERPRISE_TOKEN",
            "GITHUB_ENTERPRISE_TOKEN",
        ],
        (false, true) => &[
            "GH_TOKEN",
            "GH_ENTERPRISE_TOKEN",
            "GITHUB_ENTERPRISE_TOKEN",
            "GITHUB_TOKEN",
        ],
        (false, false) => &[],
    };

    for &var in candidates {
        if let Some(val) = lookup(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() && !trimmed.chars().any(char::is_control) {
                return Some((var, Secret::new(trimmed.to_owned())));
            }
        }
    }
    None
}

fn gh_cli_token(host: &str) -> Option<Secret> {
    let mut cmd = Command::new("gh");
    cmd.args(["auth", "token", "--hostname", host])
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_ENTERPRISE_TOKEN")
        .env_remove("GITHUB_ENTERPRISE_TOKEN")
        .env_remove("GH_HOST")
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.take(MAX_GH_TOKEN_BYTES).read_to_end(&mut buf);
        buf
    });

    let started = Instant::now();
    let status = loop {
        if started.elapsed() >= GH_TOKEN_TIMEOUT {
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

/// Resolves a host-scoped GitHub credential: `GH_TOKEN` / `GITHUB_TOKEN` (for `github.com`,
/// `*.ghe.com`, `github.localhost`, or matching `GH_HOST`), `GH_ENTERPRISE_TOKEN` /
/// `GITHUB_ENTERPRISE_TOKEN` (only when `GH_HOST` matches `host`), `gh auth token --hostname
/// <host>`, or `None` for anonymous public access.
pub fn resolve_github_token(host: &str) -> Option<Secret> {
    if let Some((source, token)) = resolve_env_token_with(host, |var| env::var(var).ok()) {
        tracing::debug!(host, source, "resolved GitHub credential");
        return Some(token);
    }

    if let Some(token) = gh_cli_token(host) {
        tracing::debug!(host, source = "gh", "resolved GitHub credential");
        return Some(token);
    }

    tracing::debug!(
        host,
        source = "anonymous",
        "no GitHub credential configured"
    );
    None
}

/// Strictly read-only GitHub REST client for local CLI target resolution.
pub struct GithubReader {
    http: Client,
    base: String,
    token: Option<Secret>,
}

fn is_valid_oid(sha: &str) -> bool {
    sha.len() >= 40 && sha.chars().all(|c| c.is_ascii_hexdigit())
}

fn missing_field(field: &str) -> ScmError {
    ScmError::new(
        ScmErrorKind::Transient,
        format!("GitHub reply missing `{field}`"),
    )
}

fn checked_oid(v: &Value, pointer: &str, label: &str) -> Result<String, ScmError> {
    let sha = v
        .pointer(pointer)
        .and_then(Value::as_str)
        .ok_or_else(|| missing_field(label))?;
    if !is_valid_oid(sha) {
        return Err(ScmError::new(
            ScmErrorKind::Transient,
            format!("GitHub reply returned malformed commit id for `{label}`"),
        ));
    }

    Ok(sha.to_owned())
}

fn format_pr_intent(title: &str, body: Option<&str>) -> Option<String> {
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

impl GithubReader {
    pub fn new(api_base: &str, token: Option<Secret>) -> Result<Self, ScmError> {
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
        })
    }

    pub fn token(&self) -> Option<&Secret> {
        self.token.as_ref()
    }

    fn scrub(&self, message: String) -> String {
        match &self.token {
            Some(secret) if !secret.expose().is_empty() => {
                message.replace(secret.expose(), "[REDACTED]")
            }
            _ => message,
        }
    }

    fn scrub_err(&self, mut err: ScmError) -> ScmError {
        err.message = self.scrub(err.message);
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
        let rate_limited =
            retry_after.is_some() || header("x-ratelimit-remaining").as_deref() == Some("0");
        let body: Value = response.json().await.unwrap_or(Value::Null);
        let message = body["message"].as_str().unwrap_or("no message");
        self.scrub_err(ScmError {
            kind: map_status(status, rate_limited, ScmCall::Read),
            message: format!("HTTP {status}: {message}"),
            retry_after_seconds: retry_after,
        })
    }

    async fn get(&self, path: &str) -> Result<Value, ScmError> {
        let mut req = self
            .http
            .request(Method::GET, format!("{}{path}", self.base))
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", API_VERSION);
        if let Some(token) = &self.token {
            let mut auth = HeaderValue::from_str(&format!("Bearer {}", token.expose()))
                .map_err(|_| ScmError::new(ScmErrorKind::Unauthorized, "invalid GitHub token"))?;
            auth.set_sensitive(true);
            req = req.header(AUTHORIZATION, auth);
        }

        let response = req.send().await.map_err(|e| {
            self.scrub_err(ScmError::new(
                ScmErrorKind::Transient,
                format!("github request: {e}"),
            ))
        })?;
        if !response.status().is_success() {
            return Err(self.failure(response).await);
        }

        response.json().await.map_err(|e| {
            self.scrub_err(ScmError::new(
                ScmErrorKind::Transient,
                format!("github reply: {e}"),
            ))
        })
    }

    async fn branch_sha(&self, owner: &str, repo: &str, branch: &str) -> Result<String, ScmError> {
        let path = format!(
            "/repos/{}/{}/branches/{}",
            encode_segment(owner),
            encode_segment(repo),
            encode_segment(branch)
        );
        let v = self.get(&path).await?;
        checked_oid(&v, "/commit/sha", "commit.sha")
    }

    async fn resolve_pull(
        &self,
        target: &GithubTarget,
        default_full_name: &str,
        number: u64,
    ) -> Result<ResolvedGithubTarget, ScmError> {
        let path = format!(
            "/repos/{}/{}/pulls/{number}",
            encode_segment(&target.owner),
            encode_segment(&target.repo),
        );
        let v = self.get(&path).await?;
        let full_name = v
            .pointer("/base/repo/full_name")
            .and_then(Value::as_str)
            .unwrap_or(default_full_name)
            .to_owned();
        let head_sha = checked_oid(&v, "/head/sha", "head.sha")?;
        let base_sha = checked_oid(&v, "/base/sha", "base.sha")?;
        let base_ref = v
            .pointer("/base/ref")
            .and_then(Value::as_str)
            .ok_or_else(|| missing_field("base.ref"))?
            .to_owned();
        let head_ref = v
            .pointer("/head/ref")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let status = if v["merged"].as_bool().unwrap_or(false) {
            PullRequestStatus::Merged
        } else if v["state"].as_str() == Some("open") {
            PullRequestStatus::Open
        } else {
            PullRequestStatus::Closed
        };
        let head_repo = v.pointer("/head/repo/full_name").and_then(Value::as_str);
        // A deleted fork has `head.repo = null`, which is still a fork head.
        let fork = head_repo.is_none_or(|hr| !hr.eq_ignore_ascii_case(&full_name));
        let title = v["title"].as_str().unwrap_or_default();
        let body = v["body"].as_str();
        Ok(ResolvedGithubTarget {
            full_name,
            base_sha,
            head_sha,
            diff_base_sha: None,
            base_ref: Some(base_ref),
            head_ref,
            fork,
            pull_number: Some(number),
            pull_status: Some(status),
            intent: format_pr_intent(title, body),
        })
    }

    async fn resolve_tree(
        &self,
        target: &GithubTarget,
        default_full_name: &str,
        branch: &str,
    ) -> Result<ResolvedGithubTarget, ScmError> {
        let repo_path = format!(
            "/repos/{}/{}",
            encode_segment(&target.owner),
            encode_segment(&target.repo),
        );
        let repo_json = self.get(&repo_path).await?;
        let full_name = repo_json["full_name"]
            .as_str()
            .unwrap_or(default_full_name)
            .to_owned();
        let default_branch = repo_json["default_branch"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| missing_field("default_branch"))?
            .to_owned();
        let base_sha = self
            .branch_sha(&target.owner, &target.repo, &default_branch)
            .await?;
        let head_sha = self.branch_sha(&target.owner, &target.repo, branch).await?;
        Ok(ResolvedGithubTarget {
            full_name,
            base_sha,
            head_sha,
            diff_base_sha: None,
            base_ref: Some(default_branch),
            head_ref: Some(branch.to_owned()),
            fork: false,
            pull_number: None,
            pull_status: None,
            intent: None,
        })
    }

    async fn resolve_compare(
        &self,
        target: &GithubTarget,
        default_full_name: String,
        base: &str,
        head: &str,
        two_dot: bool,
    ) -> Result<ResolvedGithubTarget, ScmError> {
        // GitHub's REST `/compare/{basehead}` endpoint only accepts three-dot `{base}...{head}`;
        // two-dot `/compare/A..B` URLs use `base_commit.sha` as the explicit `diff_base_sha`.
        let spec = format!(
            "{}...{}",
            encode_compare_side(base),
            encode_compare_side(head)
        );
        let path = format!(
            "/repos/{}/{}/compare/{spec}",
            encode_segment(&target.owner),
            encode_segment(&target.repo),
        );
        let v = self.get(&path).await?;
        let base_sha = checked_oid(&v, "/base_commit/sha", "base_commit.sha")?;
        let merge_base_sha = v
            .pointer("/merge_base_commit/sha")
            .and_then(Value::as_str)
            .filter(|s| is_valid_oid(s))
            .map(str::to_owned);
        let last_commit_sha = v["commits"]
            .as_array()
            .and_then(|arr| arr.last())
            .and_then(|c| c["sha"].as_str())
            .filter(|s| is_valid_oid(s))
            .map(str::to_owned);
        let head_sha = if let Some(sha) = last_commit_sha {
            sha
        } else if let Some(sha) = v
            .pointer("/head_commit/sha")
            .and_then(Value::as_str)
            .filter(|s| is_valid_oid(s))
        {
            sha.to_owned()
        } else if v["status"].as_str() == Some("behind") {
            merge_base_sha.ok_or_else(|| missing_field("merge_base_commit.sha"))?
        } else {
            base_sha.clone()
        };
        let fork = head
            .split_once(':')
            .is_some_and(|(h_owner, _)| !h_owner.eq_ignore_ascii_case(&target.owner));
        Ok(ResolvedGithubTarget {
            full_name: default_full_name,
            diff_base_sha: two_dot.then(|| base_sha.clone()),
            base_sha,
            head_sha,
            base_ref: Some(base.to_owned()),
            head_ref: Some(head.to_owned()),
            fork,
            pull_number: None,
            pull_status: None,
            intent: None,
        })
    }

    pub async fn resolve(&self, target: &GithubTarget) -> Result<ResolvedGithubTarget, ScmError> {
        let default_full_name = format!("{}/{}", target.owner, target.repo);
        match &target.kind {
            GithubTargetKind::Pull { number } => {
                self.resolve_pull(target, &default_full_name, *number).await
            }
            GithubTargetKind::Tree { branch } => {
                self.resolve_tree(target, &default_full_name, branch).await
            }
            GithubTargetKind::Compare {
                base,
                head,
                two_dot,
            } => {
                self.resolve_compare(target, default_full_name, base, head, *two_dot)
                    .await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_tokens_are_scoped_by_host_and_never_leak_cross_origin() {
        let env_map = |pairs: &[(&str, &str)]| {
            let map: Vec<(String, String)> = pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            move |key: &str| map.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
        };

        let ambient = env_map(&[
            ("GH_TOKEN", "ghp_ambient_github_com"),
            ("GITHUB_TOKEN", "ghp_fallback"),
            ("GH_ENTERPRISE_TOKEN", "ghe_unscoped"),
            ("GITHUB_ENTERPRISE_TOKEN", "ghe_unscoped_2"),
        ]);
        // Allowed default hosts receive GH_TOKEN.
        for host in [
            "github.com",
            "GitHub.COM",
            "acme.ghe.com",
            "github.localhost",
        ] {
            let (src, tok) = resolve_env_token_with(host, &ambient).expect(host);
            assert_eq!((src, tok.expose()), ("GH_TOKEN", "ghp_ambient_github_com"));
        }

        // Arbitrary, unconfigured GHE, and plain loopback hosts receive NO ambient env token.
        for host in [
            "attacker.example",
            "ghe.corp.example",
            "ghe.com",
            "api.acme.ghe.com",
            "127.0.0.1",
            "[::1]",
            "localhost",
        ] {
            assert!(
                resolve_env_token_with(host, &ambient).is_none(),
                "host {host} must not receive ambient tokens"
            );
        }

        // Setting GH_HOST scopes GH_ENTERPRISE_TOKEN / GH_TOKEN to that exact GHE host only.
        let ghe_scoped = env_map(&[
            ("GH_HOST", "ghe.corp.example"),
            ("GITHUB_TOKEN", "ghp_actions_github_com"),
            ("GH_ENTERPRISE_TOKEN", "ghe_corp_secret"),
        ]);
        let (src, tok) = resolve_env_token_with("GHE.Corp.Example", &ghe_scoped).expect("ghe");
        assert_eq!(
            (src, tok.expose()),
            ("GH_ENTERPRISE_TOKEN", "ghe_corp_secret")
        );
        let (gh_src, gh_tok) = resolve_env_token_with("github.com", &ghe_scoped).expect("gh.com");
        assert_eq!(
            (gh_src, gh_tok.expose()),
            ("GITHUB_TOKEN", "ghp_actions_github_com")
        );
        assert!(resolve_env_token_with("other-ghe.corp.example", &ghe_scoped).is_none());
    }
}
