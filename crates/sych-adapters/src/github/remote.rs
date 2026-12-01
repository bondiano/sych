//! Direct read-only GitHub targets (`OWNER/REPO#N`, `/pull/N`, `/tree/BRANCH`, `/compare/A...B`)
//! without a GitHub App installation: credential resolution, URL parsing and read-only REST calls.

use std::time::Duration;

use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, Response};
use serde_json::Value;
use sych_core::PullRequestStatus;
use sych_core::scm::{ScmCall, ScmError, ScmErrorKind, map_status};

use super::Secret;
use target::{encode_compare_side, encode_segment};

mod auth;
mod target;

pub use auth::resolve_github_token;
pub use target::{GithubTarget, GithubTargetKind, parse_github_target};

const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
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

    async fn tag_commit_sha(&self, owner: &str, repo: &str, tag: &str) -> Option<String> {
        let encoded_tag = tag
            .split('/')
            .map(encode_segment)
            .collect::<Vec<_>>()
            .join("/");
        let path = format!(
            "/repos/{}/{}/git/ref/tags/{encoded_tag}",
            encode_segment(owner),
            encode_segment(repo),
        );
        let v = self.get(&path).await.ok()?;
        let obj_type = v.pointer("/object/type").and_then(Value::as_str)?;
        let obj_sha = checked_oid(&v, "/object/sha", "object.sha").ok()?;
        match obj_type {
            "commit" => Some(obj_sha),
            "tag" => {
                let tag_path = format!(
                    "/repos/{}/{}/git/tags/{}",
                    encode_segment(owner),
                    encode_segment(repo),
                    encode_segment(&obj_sha),
                );
                let tv = self.get(&tag_path).await.ok()?;
                (tv.pointer("/object/type").and_then(Value::as_str) == Some("commit"))
                    .then(|| checked_oid(&tv, "/object/sha", "object.sha").ok())
                    .flatten()
            }
            _ => None,
        }
    }

    async fn commit_is_repo_branch_head(&self, target: &GithubTarget, head_sha: &str) -> bool {
        let path = format!(
            "/repos/{}/{}/commits/{}/branches-where-head",
            encode_segment(&target.owner),
            encode_segment(&target.repo),
            encode_segment(head_sha),
        );
        let Ok(v) = self.get(&path).await else {
            return false;
        };
        v.as_array().is_some_and(|arr| {
            arr.iter().any(|entry| {
                entry
                    .pointer("/commit/sha")
                    .and_then(Value::as_str)
                    .is_some_and(|sha| sha.eq_ignore_ascii_case(head_sha))
            })
        })
    }

    /// Verifies `head` in `/compare/{base}...{head}` belongs to `{owner}/{repo}`'s own branches or
    /// tags (never trusting raw fork-network SHAs, `{owner}:{fork_sha}` permalinks, or PR refs).
    async fn is_same_repo_compare_head(
        &self,
        target: &GithubTarget,
        head: &str,
        head_sha: &str,
    ) -> bool {
        let candidate = match head.split_once(':') {
            Some((h_owner, _)) if !h_owner.eq_ignore_ascii_case(&target.owner) => return false,
            Some((_, rest)) => rest,
            None => head,
        };
        if candidate.is_empty() {
            return false;
        }

        if let Some(branch) = candidate.strip_prefix("refs/heads/") {
            return self
                .branch_sha(&target.owner, &target.repo, branch)
                .await
                .is_ok_and(|sha| sha.eq_ignore_ascii_case(head_sha));
        }

        if let Some(tag) = candidate.strip_prefix("refs/tags/") {
            return self
                .tag_commit_sha(&target.owner, &target.repo, tag)
                .await
                .is_some_and(|sha| sha.eq_ignore_ascii_case(head_sha));
        }

        if candidate.starts_with("refs/") || candidate.starts_with("pull/") {
            return false;
        }

        if !is_valid_oid(candidate) {
            if self
                .branch_sha(&target.owner, &target.repo, candidate)
                .await
                .is_ok_and(|sha| sha.eq_ignore_ascii_case(head_sha))
            {
                return true;
            }

            if self
                .tag_commit_sha(&target.owner, &target.repo, candidate)
                .await
                .is_some_and(|sha| sha.eq_ignore_ascii_case(head_sha))
            {
                return true;
            }
        }

        self.commit_is_repo_branch_head(target, head_sha).await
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
        let fork = !self
            .is_same_repo_compare_head(target, head, &head_sha)
            .await;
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
