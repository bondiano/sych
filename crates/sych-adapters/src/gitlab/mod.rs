//! Direct read-only GitLab targets (`/-/merge_requests/N`, `/-/tree/BRANCH`, `/-/compare/A...B`)
//! on gitlab.com and self-managed hosts: credential resolution, URL parsing and REST v4 reads.
//! Webhooks and publication are the server's, and the server has no GitLab connection yet.

use serde_json::Value;
use sych_core::PullRequestStatus;
use sych_core::scm::{ScmError, ScmErrorKind};

use crate::github::Secret;
use crate::remote::{ApiReader, RemoteChange, change_intent, encode_segment, is_valid_oid};

mod auth;
mod ci;
mod target;

pub use auth::resolve_gitlab_token;
pub use ci::{
    GitlabJob, GitlabJobArtifactFile, GitlabJobEnvironment, GitlabJobPipeline, GitlabPipeline,
    GitlabRunner,
};
pub use target::{GitlabTarget, GitlabTargetKind, parse_gitlab_target};

/// HTTP Basic user of a git fetch with an OAuth or personal access token.
pub const FETCH_USER: &str = "oauth2";

fn missing_field(field: &str) -> ScmError {
    ScmError::new(
        ScmErrorKind::Transient,
        format!("GitLab reply missing `{field}`"),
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
            format!("GitLab reply returned malformed commit id for `{label}`"),
        ));
    }

    Ok(sha.to_owned())
}

struct Project {
    id: u64,
    full_name: String,
    default_branch: Option<String>,
}

/// Strictly read-only GitLab REST v4 client for local CLI target resolution.
pub struct GitlabReader {
    api: ApiReader,
}

impl GitlabReader {
    pub fn new(api_base: &str, token: Option<Secret>) -> Result<Self, ScmError> {
        Ok(Self {
            api: ApiReader::new(api_base, token, "gitlab", &[])?,
        })
    }

    pub fn token(&self) -> Option<&Secret> {
        self.api.token()
    }

    async fn project(&self, target: &GitlabTarget) -> Result<Project, ScmError> {
        let v = self
            .api
            .get(&format!("/projects/{}", encode_segment(&target.path)))
            .await?;
        let id = v["id"].as_u64().ok_or_else(|| missing_field("id"))?;
        let full_name = v["path_with_namespace"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(&target.path)
            .to_owned();
        let default_branch = v["default_branch"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Ok(Project {
            id,
            full_name,
            default_branch,
        })
    }

    /// The commit a branch or tag (`kind`: `branches`, `tags`) of the project points at.
    async fn named_commit(&self, project: u64, kind: &str, name: &str) -> Result<String, ScmError> {
        let v = self
            .api
            .get(&format!(
                "/projects/{project}/repository/{kind}/{}",
                encode_segment(name)
            ))
            .await?;
        checked_oid(&v, "/commit/id", "commit.id")
    }

    /// A compare side as the project's branch, tag or commit: `(sha, own)`. `own` holds when a
    /// branch or tag of the project points at or contains it; a commit only a fork has (GitLab
    /// shares objects across a fork network) is not the project's own code.
    async fn resolve_ref(&self, project: u64, spec: &str) -> Result<(String, bool), ScmError> {
        if !is_valid_oid(spec) {
            for kind in ["branches", "tags"] {
                match self.named_commit(project, kind, spec).await {
                    Ok(sha) => return Ok((sha, true)),
                    Err(e) if e.kind == ScmErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
        }

        let v = self
            .api
            .get(&format!(
                "/projects/{project}/repository/commits/{}",
                encode_segment(spec)
            ))
            .await?;
        let sha = checked_oid(&v, "/id", "id")?;
        // A failed probe is an error, never a quiet "not the project's own".
        let refs = self
            .api
            .get(&format!(
                "/projects/{project}/repository/commits/{sha}/refs?type=all"
            ))
            .await?;
        let own = refs.as_array().is_some_and(|a| !a.is_empty());
        Ok((sha, own))
    }

    async fn resolve_merge_request(
        &self,
        project: Project,
        iid: u64,
    ) -> Result<RemoteChange, ScmError> {
        let v = self
            .api
            .get(&format!("/projects/{}/merge_requests/{iid}", project.id))
            .await?;
        // `start_sha` is the target branch tip the diff was made against, `base_sha` their merge base.
        let base_sha = checked_oid(&v, "/diff_refs/start_sha", "diff_refs.start_sha")?;
        let diff_base_sha = checked_oid(&v, "/diff_refs/base_sha", "diff_refs.base_sha")?;
        let head_sha = checked_oid(&v, "/diff_refs/head_sha", "diff_refs.head_sha")?;
        let base_ref = v["target_branch"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| missing_field("target_branch"))?
            .to_owned();
        // `locked` is an open merge request GitLab is merging right now.
        let status = match v["state"].as_str().ok_or_else(|| missing_field("state"))? {
            "merged" => PullRequestStatus::Merged,
            "opened" | "locked" => PullRequestStatus::Open,
            _ => PullRequestStatus::Closed,
        };
        // A deleted source project has `source_project_id = null`, which is still a fork head.
        let fork = v["source_project_id"].as_u64() != Some(project.id);
        Ok(RemoteChange {
            full_name: project.full_name,
            base_sha,
            head_sha,
            diff_base_sha: Some(diff_base_sha),
            base_ref: Some(base_ref),
            head_ref: v["source_branch"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            fork,
            pull_number: Some(iid),
            pull_status: Some(status),
            intent: change_intent(
                v["title"].as_str().unwrap_or_default(),
                v["description"].as_str(),
            ),
            project_id: Some(project.id),
        })
    }

    async fn resolve_tree(&self, project: Project, branch: &str) -> Result<RemoteChange, ScmError> {
        let default_branch = project
            .default_branch
            .ok_or_else(|| missing_field("default_branch"))?;
        let base_sha = self
            .named_commit(project.id, "branches", &default_branch)
            .await?;
        let head_sha = self.named_commit(project.id, "branches", branch).await?;
        Ok(RemoteChange {
            full_name: project.full_name,
            base_sha,
            head_sha,
            diff_base_sha: None,
            base_ref: Some(default_branch),
            head_ref: Some(branch.to_owned()),
            fork: false,
            pull_number: None,
            pull_status: None,
            intent: None,
            project_id: Some(project.id),
        })
    }

    async fn resolve_compare(
        &self,
        project: Project,
        base: &str,
        head: &str,
        two_dot: bool,
    ) -> Result<RemoteChange, ScmError> {
        let (base_sha, _) = self.resolve_ref(project.id, base).await?;
        let (head_sha, own) = self.resolve_ref(project.id, head).await?;
        Ok(RemoteChange {
            full_name: project.full_name,
            diff_base_sha: two_dot.then(|| base_sha.clone()),
            base_sha,
            head_sha,
            base_ref: Some(base.to_owned()),
            head_ref: Some(head.to_owned()),
            fork: !own,
            pull_number: None,
            pull_status: None,
            intent: None,
            project_id: Some(project.id),
        })
    }

    pub async fn resolve(&self, target: &GitlabTarget) -> Result<RemoteChange, ScmError> {
        let project = self.project(target).await?;
        match &target.kind {
            GitlabTargetKind::MergeRequest { iid } => {
                self.resolve_merge_request(project, *iid).await
            }
            GitlabTargetKind::Tree { branch } => self.resolve_tree(project, branch).await,
            GitlabTargetKind::Compare {
                base,
                head,
                two_dot,
            } => self.resolve_compare(project, base, head, *two_dot).await,
        }
    }

    /// Pipelines associated with merge request `iid` (includes branch pipelines AND merged-results
    /// pipelines whose `sha` is a synthetic merge commit).
    pub async fn mr_pipelines(
        &self,
        project_id: u64,
        iid: u64,
    ) -> Result<Vec<GitlabPipeline>, ScmError> {
        let v = self
            .api
            .get(&format!(
                "/projects/{project_id}/merge_requests/{iid}/pipelines?per_page=50"
            ))
            .await?;
        serde_json::from_value(v).map_err(|e| {
            ScmError::new(ScmErrorKind::Transient, format!("gitlab MR pipelines: {e}"))
        })
    }

    /// Pipelines triggered directly on commit `sha` (for branch/compare targets without an MR).
    pub async fn commit_pipelines(
        &self,
        project_id: u64,
        sha: &str,
    ) -> Result<Vec<GitlabPipeline>, ScmError> {
        let v = self
            .api
            .get(&format!(
                "/projects/{project_id}/pipelines?sha={}&per_page=20",
                encode_segment(sha)
            ))
            .await?;
        serde_json::from_value(v).map_err(|e| {
            ScmError::new(
                ScmErrorKind::Transient,
                format!("gitlab commit pipelines: {e}"),
            )
        })
    }

    /// All jobs of `pipeline_id`, including retried instances so retry counts are exact.
    pub async fn pipeline_jobs(
        &self,
        project_id: u64,
        pipeline_id: u64,
    ) -> Result<Vec<GitlabJob>, ScmError> {
        let v = self
            .api
            .get(&format!(
                "/projects/{project_id}/pipelines/{pipeline_id}/jobs?include_retried=true&per_page=100"
            ))
            .await?;
        serde_json::from_value(v).map_err(|e| {
            ScmError::new(
                ScmErrorKind::Transient,
                format!("gitlab pipeline jobs: {e}"),
            )
        })
    }
}
