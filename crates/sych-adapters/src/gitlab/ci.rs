//! Read-only GitLab REST v4 pipeline and job DTOs for CI evidence normalization.

use serde::Deserialize;

/// One GitLab pipeline from `/merge_requests/:iid/pipelines` or `/pipelines?sha=...`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GitlabPipeline {
    pub id: u64,
    pub sha: String,
    #[serde(rename = "ref")]
    pub ref_name: Option<String>,
    pub status: String,
    pub source: Option<String>,
    pub web_url: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

/// Optional runner metadata returned on a GitLab job.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GitlabRunner {
    pub description: Option<String>,
    #[serde(default)]
    pub tag_list: Vec<String>,
}

/// Optional job archive artifact summary returned on a GitLab job.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GitlabJobArtifactFile {
    pub filename: String,
    pub size: Option<u64>,
}

/// Optional named environment attached to a GitLab job.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GitlabJobEnvironment {
    pub name: Option<String>,
}

/// Minimal pipeline reference nested inside a GitLab job reply.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GitlabJobPipeline {
    pub id: u64,
    pub sha: Option<String>,
    #[serde(rename = "ref")]
    pub ref_name: Option<String>,
    pub source: Option<String>,
}

/// One GitLab CI job returned by `GET /projects/:id/pipelines/:pipeline_id/jobs?include_retried=true`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GitlabJob {
    pub id: u64,
    pub name: String,
    pub stage: Option<String>,
    pub status: String,
    #[serde(default)]
    pub allow_failure: bool,
    pub failure_reason: Option<String>,
    pub web_url: Option<String>,
    #[serde(rename = "ref")]
    pub ref_name: Option<String>,
    pub created_at: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub artifacts_file: Option<GitlabJobArtifactFile>,
    pub artifacts_expire_at: Option<String>,
    pub runner: Option<GitlabRunner>,
    pub environment: Option<GitlabJobEnvironment>,
    pub pipeline: Option<GitlabJobPipeline>,
    #[serde(default)]
    pub tag_list: Vec<String>,
}
