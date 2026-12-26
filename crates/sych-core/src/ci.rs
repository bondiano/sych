//! Imported CI facts and normalized check/job results, bound to what was actually tested.
//!
//! A locally imported file proves nothing about its origin, so it is an author claim; a
//! disabled lint, skipped check, infrastructure failure, or unmatched revision/config is
//! recorded honestly as unknown and never reads as a pass.

mod check;
mod evidence;
mod reuse;
#[cfg(test)]
mod reuse_tests;

pub use check::{
    CiArtifactStatus, CiCheckOutcome, CiCheckRun, CiCommandConfigIdentity, CiEnvironmentIdentity,
    CiMatchStatus, CiMismatchReason, CiProvider, CiRevisionIdentity,
};
pub use reuse::{
    CiConfigExpectation, CiReuseInput, CiReuseOutcome, evaluate_check_run,
    evaluate_facts_expectation, reuse_parent_ci,
};

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::db_schema::{DbModelManifest, DbSchemaSnapshot};
use crate::kubernetes::RenderedManifests;
use crate::runtime_obs::RuntimeObservationReport;
use crate::terraform::TerraformPlan;
use crate::{
    CodeRef, GitObjectId, RunId, SchemaVersion, Sha256Digest, SourceSide, SourceSnapshotId,
    safe_http_url,
};

pub(crate) fn is_zero_u32<T: Default + PartialEq>(n: &T) -> bool {
    *n == T::default()
}

/// Sidecar describing the job that produced the reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CiManifest {
    pub schema_version: SchemaVersion,
    /// Job identity, e.g. `github:owner/repo/actions/runs/1/jobs/2`.
    pub job: String,
    /// Commit the job tested: plain hex as `git rev-parse HEAD` prints it, or `sha1:<hex>`.
    pub tested_oid: String,
    pub toolchain: String,
    pub target: String,
    #[serde(default)]
    pub features: Vec<String>,
    /// Exact command or script invoked by the job, when declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Canonical SHA-256 digest of the job/check configuration (`sha256:<hex>`), when declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_sha256: Option<String>,
    /// Runner or deployment environment identifier (e.g. `ubuntu-24.04` or `staging`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// Link to the original CI job or check run (`https://` or loopback `http://`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_url: Option<String>,
    /// Target branch commit when `tested_oid` is a synthetic merge commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_tip_oid: Option<String>,
}

/// Lines a coverage report saw executed in one file; execution, not correctness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CiCoverage {
    pub path: String,
    pub lines_found: u32,
    pub lines_hit: u32,
    /// Executed line numbers, ascending; bounded per file.
    pub hit: Vec<u32>,
}

/// How the tested tree relates to the reviewed head.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CiBindingKind {
    /// The job's checkout manifest names the requested head.
    SourceHead,
    /// A merge commit whose parents are a target commit and the requested head.
    MergeResult,
    /// The actual checkout is not proven; not evidence for a strict obligation.
    Unverified,
}

/// Where an authenticated report came from: exact provider ids, never "the latest green run".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CiOrigin {
    pub provider_instance: String,
    pub repository: String,
    pub workflow: String,
    pub run_id: u64,
    pub run_attempt: u64,
    pub job_id: u64,
    pub job_name: String,
    pub event: String,
    pub job_status: String,
    pub job_conclusion: Option<String>,
    /// Not reported by the provider: unknown, never assumed false.
    pub allow_failure: Option<bool>,
    pub execution_sha: String,
    pub source_head_sha: String,
    pub target_tip_sha: Option<String>,
    pub tested_sha: Option<String>,
    pub binding: CiBindingKind,
    pub checkout_manifest_sha256: Option<String>,
    pub artifact_id: u64,
    pub artifact_name: String,
    pub artifact_sha256: String,
    pub report_path: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    /// Provider kind; `None` in legacy records means GitHub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<CiProvider>,
    /// Validated link to the original provider job or check run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_url: Option<String>,
    /// Provider-reported failure cause (e.g. `runner_system_failure`, `timed_out`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    /// SHA-256 of the workflow/CI configuration governing this job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_sha256: Option<Sha256Digest>,
    /// Runner or CI environment label, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_name: Option<String>,
    /// Earlier attempts or retried job instances superseded by this job.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub retried_count: u32,
    /// Earlier run whose matched CI evidence was reused without re-fetching.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reused_from: Option<RunId>,
}

/// A concrete reason an expected report or check is not evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CiGap {
    pub report: String,
    /// `CI_JOB_MISSING`, `CI_JOB_SKIPPED`, `CI_JOB_CANCELLED`, `CI_JOB_INCOMPLETE`,
    /// `CI_INFRA_FAILURE`, `CI_ARTIFACT_MISSING`, `CI_ARTIFACT_EXPIRED`, `CI_ARCHIVE_REJECTED`,
    /// `CI_REPORT_MISSING`, `CI_REPORT_MALFORMED`, `CI_BINDING_UNVERIFIED`, `CI_STALE_RESULT`,
    /// `CI_STALE_MERGE_RESULT`, `CI_ENV_MISMATCH`, `CI_CONFIG_MISMATCH`,
    /// `CI_ALLOW_FAILURE_UNVERIFIED`, `CI_NOT_MAPPED`, `CI_UNAVAILABLE`.
    pub code: String,
    pub detail: String,
}

impl fmt::Display for CiGap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} for report `{}`: {}",
            self.code, self.report, self.detail
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CiFormat {
    /// `cargo check/clippy/build --message-format=json`.
    CargoJson,
    Junit,
    Sarif,
    GitlabCodeQuality,
    Lcov,
    Cobertura,
    /// A small project JSON manifest of command and test outcomes.
    SychManifest,
    /// `go test -json` (test2json events), with `-race` reports in its output.
    GoTestJson,
    /// `go test -coverprofile`.
    GoCover,
    /// `go vet -json`.
    GoVetJson,
    /// `terraform show -json` of a saved plan; reduced to allowlisted structure.
    TerraformPlan,
    /// Rendered Kubernetes manifests (`helm template`, `kustomize build`), multi-document YAML.
    KubernetesRendered,
    /// Normalized database schema snapshot (`sych schema snapshot`).
    DbSchemaSnapshot,
    /// Normalized application model manifest (`sych schema extract` or external adapter).
    DbModelManifest,
    /// Structured runtime observations (named scalars and ordered events) bound to one side.
    RuntimeObservation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CiDiagnostic {
    /// Resolved only when the report is bound to the reviewed head.
    pub code_ref: Option<CodeRef>,
    pub path: String,
    pub line: u32,
    /// `error`, `warning`, `note`, …
    pub level: String,
    /// rustc or clippy code, e.g. `E0308` or `clippy::unwrap_used`.
    pub code: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TestStatus {
    Passed,
    Failed,
    Errored,
    /// Not run: never evidence that the behaviour works.
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CiTest {
    pub name: String,
    pub suite: String,
    /// Source file when the report names one.
    pub file: Option<String>,
    pub status: TestStatus,
    pub message: Option<String>,
}

/// The limitation code of a CI report that tested another commit or an unproven checkout.
pub const STALE: &str = "STALE";
/// The limitation code of a CI report whose tested commit and toolchain are unknown.
pub const UNBOUND: &str = "UNBOUND";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CiFacts {
    pub schema_version: SchemaVersion,
    pub source_snapshot_id: SourceSnapshotId,
    pub format: CiFormat,
    /// File name of the report as given, without directories.
    pub report: String,
    pub manifest: Option<CiManifest>,
    pub diagnostics: Vec<CiDiagnostic>,
    pub tests: Vec<CiTest>,
    /// `build-finished.success` of a cargo report.
    pub build_success: Option<bool>,
    #[serde(default)]
    pub limitations: Vec<String>,
    #[serde(default)]
    pub coverage: Vec<CiCoverage>,
    /// Set when the report was fetched from authenticated CI; local imports have none.
    #[serde(default)]
    pub origin: Option<CiOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terraform: Option<TerraformPlan>,
    /// `<profile> in <image>` of a targeted check Sych ran itself on the pinned head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kubernetes: Option<RenderedManifests>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_schema_snapshot: Option<Box<DbSchemaSnapshot>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_model_manifest: Option<Box<DbModelManifest>>,
    /// Side observed for isolated execution (`DiffBase` or `Head`); `None` for legacy/CI reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<SourceSide>,
    /// Structured runtime observations parsed from `runtime_observation` or opted-in `sych_manifest`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_observations: Option<Box<RuntimeObservationReport>>,
}

impl CiManifest {
    pub fn tested(&self, like: &GitObjectId) -> Option<GitObjectId> {
        let hex = self.tested_oid.rsplit(':').next().unwrap_or_default();
        GitObjectId::new(like.algorithm(), hex).ok()
    }

    pub(crate) fn target_tip(&self, like: &GitObjectId) -> Option<GitObjectId> {
        let raw = self.target_tip_oid.as_deref()?;
        let hex = raw.rsplit(':').next().unwrap_or_default();
        GitObjectId::new(like.algorithm(), hex).ok()
    }

    pub(crate) fn parsed_config_sha256(&self) -> Option<Sha256Digest> {
        let raw = self.config_sha256.as_deref()?.trim();
        if raw.starts_with("sha256:") {
            raw.parse().ok()
        } else {
            format!("sha256:{raw}").parse().ok()
        }
    }

    /// Validated link to the original job, when declared and safe.
    #[must_use]
    pub fn safe_job_url(&self) -> Option<String> {
        self.job_url.as_deref().and_then(safe_http_url)
    }
}

impl CiOrigin {
    /// Validated link to the original job, when present and safe.
    #[must_use]
    pub fn safe_job_url(&self) -> Option<String> {
        self.job_url.as_deref().and_then(safe_http_url)
    }

    /// Provider kind, defaulting to GitHub for records written before `provider` existed.
    #[must_use]
    pub const fn effective_provider(&self) -> CiProvider {
        match self.provider {
            Some(p) => p,
            None => CiProvider::Github,
        }
    }
}

impl CiFacts {
    pub fn new(source_snapshot_id: SourceSnapshotId, format: CiFormat, report: String) -> Self {
        Self {
            schema_version: SchemaVersion,
            source_snapshot_id,
            format,
            report,
            manifest: None,
            diagnostics: Vec::new(),
            tests: Vec::new(),
            build_success: None,
            limitations: Vec::new(),
            coverage: Vec::new(),
            origin: None,
            terraform: None,
            kubernetes: None,
            db_schema_snapshot: None,
            db_model_manifest: None,
            runner: None,
            side: None,
            runtime_observations: None,
        }
    }
}
