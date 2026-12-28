//! GitHub App adapter: webhook admission checks, App credentials and the
//! normalized read operations. Writes and reconciliation build on [`Github`].

mod actions;
mod app;
mod client;
mod comments;
mod oauth;
pub mod remote;
mod reviews;
pub mod webhook;

use serde_json::Value;
use sych_core::Timestamp;
use sych_core::scm::{ProviderCapabilities, RepositoryRef, ScmError, ScmErrorKind};

pub use actions::{
    Artifact, CheckRunApp, CheckRunOutput, CheckRunSuite, CommitCheckRun, Job, WorkflowRun,
    host_allowed,
};
pub use app::{AppKey, InstallationToken, Secret, TokenCache, TokenScope};
pub use client::{Github, Installation};
pub use comments::{Comment, MAX_COMMENTS, own_comment};
pub use remote::{
    FetchedPull, FetchedPullFiles, FetchedReviewHistory, GithubReader, GithubRepoTarget,
    GithubTarget, GithubTargetKind, ReviewFetchLimits, parse_github_repo, parse_github_target,
    resolve_github_token,
};
pub use reviews::{CheckOutput, CheckRun};

/// HTTP Basic user of a git fetch with an installation or personal token.
pub const FETCH_USER: &str = "x-access-token";

/// GitHub lists at most this many files of a pull request.
pub const MAX_PR_FILES: usize = 3000;

/// Capabilities from the permissions an installation was granted. Every read and write the
/// flow uses is checked; `checks_write` matters only when check runs are enabled.
pub fn capabilities(permissions: &Value) -> ProviderCapabilities {
    let level = |name: &str| permissions[name].as_str().unwrap_or("none");
    let read = |name: &str| matches!(level(name), "read" | "write" | "admin");
    let write = |name: &str| matches!(level(name), "write" | "admin");
    let contents = read("contents");
    let pulls = read("pull_requests");
    let actions = read("actions");
    ProviderCapabilities {
        change_refs: pulls,
        full_diff: pulls && contents,
        blobs: contents,
        ci_runs: actions || read("checks"),
        ci_artifacts: actions,
        own_comments: pulls,
        summary_write: write("pull_requests"),
        inline_write: write("pull_requests"),
        // Collaborator permission is readable with `metadata`, which every App has.
        actor_permissions: read("metadata"),
        reconciliation: pulls,
        checks_write: write("checks"),
        max_diff_files: u32::try_from(MAX_PR_FILES).unwrap_or(u32::MAX),
    }
}

/// Maximum bytes kept from a pull request's title or body (matching `--intent-file`).
const MAX_DESCRIPTION_BYTES: usize = 1 << 20;

/// The current state of a pull request, read from the API rather than the webhook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullState {
    pub number: u64,
    pub open: bool,
    pub merged: bool,
    pub draft: bool,
    pub title: Option<String>,
    pub body: Option<String>,
    pub head_sha: String,
    /// `owner/name` of the head repository; `None` when the fork was deleted.
    pub head_repo: Option<String>,
    pub base_ref: String,
    pub base_sha: String,
    pub changed_files: u64,
    pub merge_commit_sha: Option<String>,
    pub merged_at: Option<Timestamp>,
}

fn missing(field: &str) -> ScmError {
    ScmError::new(
        ScmErrorKind::Transient,
        format!("pull request without {field}"),
    )
}

fn bounded(s: &str) -> String {
    s[..s.floor_char_boundary(MAX_DESCRIPTION_BYTES)].to_owned()
}

impl PullState {
    pub fn from_json(v: &Value) -> Result<Self, ScmError> {
        let text = |p: &str| v.pointer(p).and_then(Value::as_str).map(str::to_owned);
        let capped = |p: &str| v.pointer(p).and_then(Value::as_str).map(bounded);
        Ok(Self {
            number: v["number"].as_u64().ok_or_else(|| missing("number"))?,
            open: v["state"].as_str() == Some("open"),
            merged: v["merged"].as_bool().unwrap_or(false),
            draft: v["draft"].as_bool().unwrap_or(false),
            title: capped("/title"),
            body: capped("/body"),
            head_sha: text("/head/sha").ok_or_else(|| missing("head.sha"))?,
            head_repo: text("/head/repo/full_name"),
            base_ref: text("/base/ref").ok_or_else(|| missing("base.ref"))?,
            base_sha: text("/base/sha").ok_or_else(|| missing("base.sha"))?,
            changed_files: v["changed_files"].as_u64().unwrap_or(0),
            merge_commit_sha: text("/merge_commit_sha"),
            merged_at: text("/merged_at").and_then(|s| s.parse::<Timestamp>().ok()),
        })
    }

    pub fn fork(&self, full_name: &str) -> bool {
        self.head_repo.as_deref() != Some(full_name)
    }

    /// Pull request description for review intent: `title` and `body` when `body` is non-empty,
    /// or `None` when the pull request has no description so commit messages are used instead.
    pub fn description(&self) -> Option<String> {
        let body = self
            .body
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let title = self
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        Some(match title {
            Some(title) => format!("{title}\n\n{body}"),
            None => body.to_owned(),
        })
    }
}

impl Github {
    pub async fn pull(
        &self,
        repo: &str,
        number: u64,
        token: &Secret,
    ) -> Result<PullState, ScmError> {
        let v: Value = self
            .get(&format!("/repos/{repo}/pulls/{number}"), token)
            .await?;
        PullState::from_json(&v)
    }

    /// Changed files as the provider lists them. Over [`MAX_PR_FILES`] the list is cut, which
    /// is an `INCOMPLETE_DIFF` for the caller: it falls back to local Git or reports the gap.
    pub async fn pull_files(
        &self,
        repo: &str,
        number: u64,
        token: &Secret,
    ) -> Result<Vec<Value>, ScmError> {
        let (files, complete) = self
            .list(
                &format!("/repos/{repo}/pulls/{number}/files"),
                token,
                MAX_PR_FILES,
            )
            .await?;
        if complete {
            Ok(files)
        } else {
            Err(ScmError::new(
                ScmErrorKind::IncompleteDiff,
                format!("the files API lists at most {MAX_PR_FILES} files"),
            ))
        }
    }

    /// `admin | maintain | write | triage | read | none` of `login` on `repo`.
    pub async fn permission(
        &self,
        repo: &str,
        login: &str,
        token: &Secret,
    ) -> Result<String, ScmError> {
        let v: Value = self
            .get(
                &format!("/repos/{repo}/collaborators/{login}/permission"),
                token,
            )
            .await?;
        // `permission` folds maintain into write and triage into read; `role_name` keeps them,
        // and a custom role falls back to its base.
        let role = v["role_name"]
            .as_str()
            .filter(|r| matches!(*r, "admin" | "maintain" | "write" | "triage" | "read"));
        Ok(role
            .or_else(|| v["permission"].as_str())
            .unwrap_or("none")
            .to_owned())
    }

    /// Open pull requests, for reconciliation after downtime.
    pub async fn open_pulls(&self, repo: &str, token: &Secret) -> Result<Vec<PullState>, ScmError> {
        let (pulls, _) = self
            .list(&format!("/repos/{repo}/pulls?state=open"), token, 1_000)
            .await?;
        pulls.iter().map(PullState::from_json).collect()
    }

    /// The repository's stable id and name.
    pub async fn repository(&self, repo: &str, token: &Secret) -> Result<RepositoryRef, ScmError> {
        let v: Value = self.get(&format!("/repos/{repo}"), token).await?;
        Ok(RepositoryRef {
            external_id: v["id"].as_u64().ok_or_else(|| missing("id"))?.to_string(),
            full_name: v["full_name"]
                .as_str()
                .ok_or_else(|| missing("full_name"))?
                .to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn capabilities_follow_granted_permissions() {
        let full = capabilities(&json!({"contents": "read", "pull_requests": "write",
            "actions": "read", "metadata": "read"}));
        assert!(full.missing(false).is_empty(), "{:?}", full.missing(false));
        assert_eq!(full.missing(true), ["checks_write"]);
        let read_only = capabilities(&json!({"contents": "read", "pull_requests": "read",
            "metadata": "read"}));
        assert_eq!(
            read_only.missing(false),
            ["ci_runs", "ci_artifacts", "summary_write", "inline_write"]
        );
    }

    fn pull_value(title: Option<&str>, body: Option<&str>) -> Value {
        json!({
            "number": 7,
            "state": "open",
            "merged": false,
            "draft": false,
            "title": title,
            "body": body,
            "head": {"sha": "abc", "repo": {"full_name": "o/r"}},
            "base": {"ref": "main", "sha": "def", "repo": {"full_name": "o/r"}}
        })
    }

    #[test]
    fn pull_state_description_combines_title_and_non_empty_body() {
        let full = PullState::from_json(&pull_value(
            Some("  Fix retry bound "),
            Some(" Stops after MAX_RETRIES.\r\n"),
        ))
        .expect("pull");
        assert_eq!(
            full.description().as_deref(),
            Some("Fix retry bound\n\nStops after MAX_RETRIES.")
        );

        let body_only =
            PullState::from_json(&pull_value(None, Some("Body without title"))).expect("pull");
        assert_eq!(
            body_only.description().as_deref(),
            Some("Body without title")
        );

        for empty in [None, Some(""), Some("  \r\n\t ")] {
            let without_body =
                PullState::from_json(&pull_value(Some("Title alone"), empty)).expect("pull");
            assert_eq!(without_body.description(), None);
        }
    }

    #[test]
    fn pull_state_caps_oversized_text_on_char_boundary() {
        let oversized = "я".repeat((MAX_DESCRIPTION_BYTES / 2) + 10);
        let pull = PullState::from_json(&pull_value(Some("t"), Some(&oversized))).expect("pull");
        let body = pull.body.as_deref().expect("body");
        assert!(body.len() <= MAX_DESCRIPTION_BYTES, "len = {}", body.len());
        assert!(body.chars().all(|c| c == 'я'));
    }

    #[test]
    fn pull_state_parses_optional_merge_metadata() {
        let mut raw = pull_value(Some("Merge me"), Some("details"));
        raw["state"] = json!("closed");
        raw["merged"] = json!(true);
        raw["merge_commit_sha"] = json!("deadbeef");
        raw["merged_at"] = json!("2026-10-30T12:00:00Z");
        let merged = PullState::from_json(&raw).expect("merged pull");
        assert!(merged.merged);
        assert_eq!(merged.merge_commit_sha.as_deref(), Some("deadbeef"));
        assert_eq!(
            merged.merged_at,
            Some("2026-10-30T12:00:00Z".parse::<Timestamp>().expect("ts"))
        );

        let open = PullState::from_json(&pull_value(None, None)).expect("open pull");
        assert_eq!(open.merge_commit_sha, None);
        assert_eq!(open.merged_at, None);
    }
}
