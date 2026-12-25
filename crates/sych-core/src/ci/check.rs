//! Provider-neutral CI check runs and job results (GitHub Check Runs, GitHub Actions jobs,
//! and GitLab CI jobs), carrying exact revision, environment, and command/config identity
//! plus validated links to the original jobs.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{CiBindingKind, CiGap, is_zero_u32};
use crate::{
    BindingKind, Completeness, Evidence, EvidenceBinding, EvidenceId, EvidenceKind, GitObjectId,
    Producer, RunId, SchemaVersion, Sha256Digest, SourceSnapshot, SourceSnapshotId, Timestamp,
    TrustClass, Validity, canonical_sha256, derived_uuid, safe_http_url,
};

/// CI provider that produced a check run or job result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CiProvider {
    Github,
    Gitlab,
    Local,
}

impl CiProvider {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Gitlab => "gitlab",
            Self::Local => "local",
        }
    }
}

/// Normalized terminal or active outcome of a CI check run or job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CiCheckOutcome {
    Passed,
    Failed,
    Skipped,
    Cancelled,
    InfrastructureFailure,
    Incomplete,
    Unknown,
}

impl CiCheckOutcome {
    /// Whether the check actually ran its commands to completion (pass or real failure).
    #[must_use]
    pub const fn is_completed_execution(self) -> bool {
        matches!(self, Self::Passed | Self::Failed)
    }
}

/// Exact reason a CI check run or prior CI report could not be matched or reused as valid evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CiMismatchReason {
    /// Tested revision does not equal the reviewed head commit.
    StaleRevision,
    /// Synthetic merge commit tested an older target branch tip than the reviewed `target_tip`.
    TargetTipDrift,
    /// Synthetic merge commit parents could not be verified as `[target_tip, head]`.
    SyntheticMergeUnverified,
    /// Actual checked-out commit is not proven.
    UnprovenCheckout,
    /// Toolchain, target, runner, or deployment environment differs or is missing.
    EnvironmentMismatch,
    /// Workflow/CI config digest, command, stage, or feature flags differ or are missing.
    CommandConfigMismatch,
    /// Check or job was skipped or manual/neutral and did not execute.
    JobSkipped,
    /// Check or job was cancelled before completing.
    JobCancelled,
    /// Runner, scheduler, timeout, or startup infrastructure failure prevented a valid run.
    InfrastructureFailure,
    /// Check or job has not completed yet.
    JobIncomplete,
    /// Expected CI artifact was not uploaded by the job.
    ArtifactMissing,
    /// Expected CI artifact expired before download.
    ArtifactExpired,
    /// Job failed with `allow_failure: true`; never treated as a verified pass.
    AllowFailureUnverified,
}

impl CiMismatchReason {
    /// Stable `CI_*` gap code reported in `unresolved_questions` and `CiGap`.
    #[must_use]
    pub const fn gap_code(self) -> &'static str {
        match self {
            Self::StaleRevision => "CI_STALE_RESULT",
            Self::TargetTipDrift => "CI_STALE_MERGE_RESULT",
            Self::SyntheticMergeUnverified | Self::UnprovenCheckout => "CI_BINDING_UNVERIFIED",
            Self::EnvironmentMismatch => "CI_ENV_MISMATCH",
            Self::CommandConfigMismatch => "CI_CONFIG_MISMATCH",
            Self::JobSkipped => "CI_JOB_SKIPPED",
            Self::JobCancelled => "CI_JOB_CANCELLED",
            Self::InfrastructureFailure => "CI_INFRA_FAILURE",
            Self::JobIncomplete => "CI_JOB_INCOMPLETE",
            Self::ArtifactMissing => "CI_ARTIFACT_MISSING",
            Self::ArtifactExpired => "CI_ARTIFACT_EXPIRED",
            Self::AllowFailureUnverified => "CI_ALLOW_FAILURE_UNVERIFIED",
        }
    }

    #[must_use]
    pub const fn detail(self) -> &'static str {
        match self {
            Self::StaleRevision => "tested commit does not match the reviewed head",
            Self::TargetTipDrift => {
                "synthetic merge commit tested a different target tip than the reviewed target_tip"
            }
            Self::SyntheticMergeUnverified => {
                "synthetic merge commit parents could not be verified against target_tip and head"
            }
            Self::UnprovenCheckout => "checked-out commit is not proven",
            Self::EnvironmentMismatch => {
                "CI environment, runner, toolchain or target does not match"
            }
            Self::CommandConfigMismatch => {
                "CI workflow, command, features or configuration digest does not match"
            }
            Self::JobSkipped => "check/job was skipped or did not execute",
            Self::JobCancelled => "check/job was cancelled",
            Self::InfrastructureFailure => "CI infrastructure or runner failure",
            Self::JobIncomplete => "check/job is still incomplete",
            Self::ArtifactMissing => "expected CI artifact is missing",
            Self::ArtifactExpired => "expected CI artifact has expired",
            Self::AllowFailureUnverified => {
                "job failed with allow_failure=true; outcome is unknown rather than passing"
            }
        }
    }
}

/// Exact Git revision identity tested by a CI check run or job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CiRevisionIdentity {
    /// Commit SHA attached to the pipeline, workflow run, or check run by the provider.
    pub execution_sha: String,
    /// Reviewed PR/MR source head commit SHA.
    pub source_head_sha: String,
    /// First parent commit SHA when `binding` is `MERGE_RESULT` (the merged target commit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_tip_sha: Option<String>,
    /// Exact commit SHA proven to have been checked out and tested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested_sha: Option<String>,
    pub binding: CiBindingKind,
    /// True when the job ran on a synthetic merge commit (`refs/pull/N/merge`, GitLab merged
    /// results pipeline, or any 2-parent merge commit distinct from `source_head_sha`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub synthetic_merge: bool,
}

/// Execution environment identity of a CI check run or job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CiEnvironmentIdentity {
    pub provider: CiProvider,
    pub provider_instance: String,
    pub repository: String,
    /// Runner label, OS, or image identifier, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolchain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// CI deployment or named environment (e.g. GitLab `environment.name`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
}

/// Command and configuration identity of a CI check run or job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CiCommandConfigIdentity {
    /// Workflow file (`.github/workflows/ci.yml`), pipeline source/config, or check suite app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    pub job_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
    /// Canonical SHA-256 of the CI workflow/job configuration files active on this revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_sha256: Option<Sha256Digest>,
}

/// Artifact availability state of a normalized CI job.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CiArtifactStatus {
    #[default]
    NotExpected,
    Present {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sha256: Option<Sha256Digest>,
    },
    Missing {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected: Option<String>,
    },
    Expired {
        name: String,
    },
}

/// Whether a normalized CI check run matched the reviewed revision, environment, and config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CiMatchStatus {
    Matched,
    Unmatched { reasons: Vec<CiMismatchReason> },
}

/// Normalized GitHub check run, GitHub Actions job, or GitLab CI job result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CiCheckRun {
    pub schema_version: SchemaVersion,
    pub source_snapshot_id: SourceSnapshotId,
    pub provider: CiProvider,
    pub provider_instance: String,
    pub repository: String,
    /// Provider-assigned check run ID or job ID.
    pub external_id: String,
    /// Owning workflow run ID, check suite ID, or pipeline ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline_or_run_id: Option<String>,
    /// Attempt number (1-indexed).
    pub attempt: u64,
    /// Number of superseded earlier attempts or retried job instances for the same name.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub retried_count: u32,
    pub name: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_conclusion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    pub outcome: CiCheckOutcome,
    /// Whether the provider marked the job allowed to fail (`None` when unreported, e.g. GitHub).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_failure: Option<bool>,
    /// Validated link to the original job or check run on the CI provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_url: Option<String>,
    pub revision: CiRevisionIdentity,
    pub environment: CiEnvironmentIdentity,
    pub command_config: CiCommandConfigIdentity,
    /// Canonical SHA-256 of `(revision, environment, command_config)`.
    pub identity_sha256: Sha256Digest,
    #[serde(default)]
    pub artifact_status: CiArtifactStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    /// Earlier run whose matching check evidence was reused without re-fetching.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reused_from: Option<RunId>,
    pub match_status: CiMatchStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limitations: Vec<String>,
}

/// Computes the canonical digest of `(revision, environment, command_config)`.
#[must_use]
pub fn compute_identity_sha256(
    revision: &CiRevisionIdentity,
    environment: &CiEnvironmentIdentity,
    command_config: &CiCommandConfigIdentity,
) -> Sha256Digest {
    #[derive(Serialize)]
    struct Identity<'a> {
        revision: &'a CiRevisionIdentity,
        environment: &'a CiEnvironmentIdentity,
        command_config: &'a CiCommandConfigIdentity,
    }

    canonical_sha256(&Identity {
        revision,
        environment,
        command_config,
    })
    .unwrap_or_else(|_| crate::sha256(b"ci-identity-error"))
}

impl CiCheckRun {
    /// Deterministic evidence ID scoped to this snapshot and normalized check record.
    #[must_use]
    pub fn evidence_id(&self) -> EvidenceId {
        let hash = canonical_sha256(self)
            .map(|d| d.hex().to_owned())
            .unwrap_or_default();
        EvidenceId(derived_uuid(&[
            "ci_check",
            &self.source_snapshot_id.0.to_string(),
            &hash,
        ]))
    }

    /// Validated link to the original job, when present and safe.
    #[must_use]
    pub fn safe_job_url(&self) -> Option<String> {
        self.job_url.as_deref().and_then(safe_http_url)
    }

    /// Whether this check run is valid, matched evidence for the reviewed snapshot.
    #[must_use]
    pub fn is_matched(&self) -> bool {
        matches!(self.match_status, CiMatchStatus::Matched)
            && self.outcome.is_completed_execution()
            && !(self.outcome == CiCheckOutcome::Failed && self.allow_failure == Some(true))
    }

    /// Recomputes `identity_sha256` from the current revision, environment, and command/config.
    pub fn refresh_identity(&mut self) {
        self.identity_sha256 =
            compute_identity_sha256(&self.revision, &self.environment, &self.command_config);
    }

    /// Converts an unmatched or non-evidence check run into a concrete `CiGap` (`UNKNOWN`),
    /// preserving the original job URL when available.
    #[must_use]
    pub fn to_gap(&self) -> Option<CiGap> {
        let CiMatchStatus::Unmatched { reasons } = &self.match_status else {
            return None;
        };
        let primary = reasons
            .first()
            .copied()
            .unwrap_or(CiMismatchReason::UnprovenCheckout);
        let mut details: Vec<String> = reasons.iter().map(|r| r.detail().to_owned()).collect();
        if let Some(reason) = &self.failure_reason {
            details.push(format!("provider failure_reason={reason}"));
        }

        if let Some(url) = self.safe_job_url() {
            details.push(format!("job={url}"));
        }

        Some(CiGap {
            report: self.name.clone(),
            code: primary.gap_code().to_owned(),
            detail: details.join("; "),
        })
    }

    /// External input evidence record for this normalized check run.
    pub fn to_evidence(
        &self,
        snapshot: &SourceSnapshot,
        observed_at: Timestamp,
    ) -> Result<Evidence, serde_json::Error> {
        let validity = match (&self.match_status, self.outcome) {
            (CiMatchStatus::Matched, CiCheckOutcome::Passed | CiCheckOutcome::Failed) => {
                Validity::Valid
            }
            (_, CiCheckOutcome::InfrastructureFailure) => Validity::Failed,
            (CiMatchStatus::Unmatched { reasons }, _)
                if reasons.iter().any(|r| {
                    matches!(
                        r,
                        CiMismatchReason::JobSkipped
                            | CiMismatchReason::JobCancelled
                            | CiMismatchReason::JobIncomplete
                            | CiMismatchReason::ArtifactMissing
                            | CiMismatchReason::ArtifactExpired
                    )
                }) =>
            {
                Validity::Unavailable
            }
            _ => Validity::Stale,
        };
        let mut limitations = self.limitations.clone();
        match self.provider {
            CiProvider::Github | CiProvider::Gitlab => {
                limitations.push(format!(
                    "AUTHENTICATED_CI {} check `{}`: origin is established, the test oracle is not independent",
                    self.provider.as_str(),
                    self.name
                ));
            }
            CiProvider::Local => {
                limitations.push("imported locally: origin is not authenticated".into());
            }
        }
        if let Some(reused) = self.reused_from {
            limitations.push(format!(
                "CI_REUSED_FROM {reused}: matched revision, environment and config identity"
            ));
        }

        if let Some(url) = self.safe_job_url() {
            limitations.push(format!("job_url: {url}"));
        }

        if let CiMatchStatus::Unmatched { reasons } = &self.match_status {
            for r in reasons {
                limitations.push(format!("{}: {}", r.gap_code(), r.detail()));
            }
        }

        let trust_class = match self.provider {
            CiProvider::Github | CiProvider::Gitlab => TrustClass::AuthenticatedCi,
            CiProvider::Local => TrustClass::AuthorClaim,
        };
        let env_id = self.safe_job_url().unwrap_or_else(|| {
            format!(
                "{}:{}/{}/{}",
                self.provider.as_str(),
                self.provider_instance,
                self.repository,
                self.external_id
            )
        });
        Ok(Evidence {
            schema_version: SchemaVersion,
            id: self.evidence_id(),
            kind: EvidenceKind::Test,
            source_snapshot_id: self.source_snapshot_id.clone(),
            producer: Producer {
                name: format!("{}_ci_check", self.provider.as_str()),
                version: self
                    .environment
                    .toolchain
                    .clone()
                    .unwrap_or_else(|| "unknown".into()),
                config_hash: Some(self.identity_sha256.clone()),
            },
            binding: EvidenceBinding {
                kind: BindingKind::Ci,
                head_oid: Some(snapshot.head.clone()),
                target_tip_oid: Some(snapshot.target_tip.clone()),
                tested_oid: self
                    .revision
                    .tested_sha
                    .as_deref()
                    .and_then(|t| GitObjectId::new(snapshot.head.algorithm(), t).ok()),
                environment_id: Some(env_id),
            },
            validity,
            completeness: if self.is_matched() {
                Completeness::Partial
            } else {
                Completeness::Unknown
            },
            trust_class,
            artifact_sha256: canonical_sha256(self)?,
            code_refs: Vec::new(),
            limitations,
            observed_at,
        })
    }
}
