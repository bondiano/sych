//! Bounded remote check dispatch contracts, worker registration states, evidence acceptance
//! validation, and explicit coverage-gap mapping (`#372`).
//!
//! Publishing credentials and review decisions remain strictly on the control-plane server.
//! Workers receive only bounded, secret-free assignment payloads and return bounded, redacted
//! evidence envelopes validated against the exact dispatched assignment.

#[cfg(test)]
mod tests;
mod validate;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::invariants::FocusedTestSpec;
use crate::runtime_env::EnvironmentPrepMode;
use crate::typed_checks::TypedCheckPlan;
use crate::{
    AssignmentId, CiGap, EnvironmentId, GitObjectId, RunId, SchemaVersion, Sha256Digest,
    SourceSide, WorkerId,
};

pub use validate::{
    ResultValidationContext, assert_no_control_plane_secrets, redact_result_envelope,
    validate_assignment_result, verify_comparable_environments,
};

/// Operational lifecycle state of a registered execution worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WorkerStatus {
    /// Eligible to claim new assignments and submit results.
    Active,
    /// Finishes already-claimed work cleanly; refuses new claims.
    Draining,
    /// Immediately invalidated; leases are reclaimed and claims/submissions are rejected.
    Revoked,
}

impl WorkerStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "ACTIVE",
            Self::Draining => "DRAINING",
            Self::Revoked => "REVOKED",
        }
    }

    #[must_use]
    pub fn parse_stored(raw: &str) -> Option<Self> {
        match raw {
            "ACTIVE" => Some(Self::Active),
            "DRAINING" => Some(Self::Draining),
            "REVOKED" => Some(Self::Revoked),
            _ => None,
        }
    }
}

/// Lifecycle state of one bounded check assignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AssignmentState {
    Queued,
    Claimed,
    Accepted,
    Failed,
    Cancelled,
    Expired,
}

impl AssignmentState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "QUEUED",
            Self::Claimed => "CLAIMED",
            Self::Accepted => "ACCEPTED",
            Self::Failed => "FAILED",
            Self::Cancelled => "CANCELLED",
            Self::Expired => "EXPIRED",
        }
    }

    #[must_use]
    pub fn parse_stored(raw: &str) -> Option<Self> {
        match raw {
            "QUEUED" => Some(Self::Queued),
            "CLAIMED" => Some(Self::Claimed),
            "ACCEPTED" => Some(Self::Accepted),
            "FAILED" => Some(Self::Failed),
            "CANCELLED" => Some(Self::Cancelled),
            "EXPIRED" => Some(Self::Expired),
            _ => None,
        }
    }

    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Accepted | Self::Failed | Self::Cancelled | Self::Expired
        )
    }
}

/// Registered execution worker metadata; never includes the worker bearer token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerRegistration {
    pub worker_id: WorkerId,
    pub tenant_id: String,
    pub name: String,
    pub profiles: Vec<String>,
    pub platforms: Vec<String>,
    pub capacity: u32,
    pub status: WorkerStatus,
    pub last_heartbeat_at: i64,
    pub created_by: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_reason: Option<String>,
}

/// Resource limits carried inside a bounded worker assignment payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AssignmentResources {
    pub memory_mb: u32,
    pub cpu_millis: u32,
    pub pids: u32,
    pub timeout_seconds: u32,
}

/// Secret-free execution payload dispatched to an isolated worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AssignmentPayload {
    pub profile_name: String,
    pub image: String,
    pub argv: Vec<String>,
    pub label: String,
    pub side: SourceSide,
    pub commit_oid: GitObjectId,
    pub scenario_id: String,
    pub environment_id: EnvironmentId,
    pub input_digest: Sha256Digest,
    pub platform: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<(String, String)>,
    pub resources: AssignmentResources,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<FocusedTestSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typed_checks: Option<TypedCheckPlan>,
}

/// Durable, fenced assignment record binding a check to scope, run, generation, side, scenario,
/// environment, and deadline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckAssignment {
    #[serde(default)]
    pub schema_version: SchemaVersion,
    pub assignment_id: AssignmentId,
    pub tenant_id: String,
    pub access_scope: String,
    pub run_id: RunId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_id: Option<i64>,
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_job_id: Option<i64>,
    pub parent_lease_epoch: i64,
    pub side: SourceSide,
    pub commit_oid: GitObjectId,
    pub scenario_id: String,
    pub profile_name: String,
    pub platform: String,
    pub environment_id: EnvironmentId,
    pub input_digest: Sha256Digest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    pub state: AssignmentState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<WorkerId>,
    pub lease_epoch: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_until: Option<i64>,
    pub deadline: i64,
    pub attempts: u32,
    pub max_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
}

/// Bounded, redacted evidence returned by a worker for one claimed assignment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AssignmentResultEnvelope {
    #[serde(default)]
    pub schema_version: SchemaVersion,
    pub assignment_id: AssignmentId,
    pub worker_id: WorkerId,
    pub lease_epoch: i64,
    pub generation: u64,
    pub side: SourceSide,
    pub commit_oid: GitObjectId,
    pub scenario_id: String,
    pub profile_name: String,
    pub environment_id: EnvironmentId,
    pub input_digest: Sha256Digest,
    pub stdout: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<String>,
    pub left_out: usize,
    pub prep_mode: EnvironmentPrepMode,
    pub prep_duration_ms: u64,
    pub exec_duration_ms: u64,
}

/// Explicit coverage gap codes surfaced when remote environment preparation, worker capacity,
/// or assignment acceptance fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DispatchGapCode {
    EnvironmentIncompatible,
    RemoteCapacityUnavailable,
    EnvironmentSetupFailed,
    AssignmentTimedOut,
    AssignmentCancelled,
    AssignmentEvidenceRejected,
    ExecutionRefused,
}

impl DispatchGapCode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EnvironmentIncompatible => "ENVIRONMENT_INCOMPATIBLE",
            Self::RemoteCapacityUnavailable => "REMOTE_CAPACITY_UNAVAILABLE",
            Self::EnvironmentSetupFailed => "ENVIRONMENT_SETUP_FAILED",
            Self::AssignmentTimedOut => "ASSIGNMENT_TIMED_OUT",
            Self::AssignmentCancelled => "ASSIGNMENT_CANCELLED",
            Self::AssignmentEvidenceRejected => "ASSIGNMENT_EVIDENCE_REJECTED",
            Self::ExecutionRefused => "EXECUTION_REFUSED",
        }
    }

    #[must_use]
    pub fn into_gap(self, report_label: &str, detail: impl Into<String>) -> CiGap {
        CiGap {
            report: format!("execution:{report_label}"),
            code: self.as_str().to_owned(),
            detail: detail.into(),
        }
    }
}

/// Why a worker-submitted result envelope or dispatch payload was rejected.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EvidenceRejection {
    #[error(
        "worker tenant `{worker_tenant}` does not match assignment tenant `{assignment_tenant}`"
    )]
    TenantMismatch {
        worker_tenant: String,
        assignment_tenant: String,
    },
    #[error("worker `{0}` is revoked and cannot submit evidence")]
    WorkerRevoked(WorkerId),
    #[error("worker `{got}` does not hold assignment lease (expected `{expected:?}`)")]
    WorkerMismatch {
        expected: Option<WorkerId>,
        got: WorkerId,
    },
    #[error("assignment is `{0:?}`, not CLAIMED")]
    NotClaimed(AssignmentState),
    #[error("stale lease epoch {got}; current epoch is {expected}")]
    StaleLeaseEpoch { expected: i64, got: i64 },
    #[error("stale generation {got}; current generation is {current}")]
    StaleGeneration { current: u64, got: u64 },
    #[error("assignment id mismatch: expected `{expected}`, got `{got}`")]
    AssignmentIdMismatch {
        expected: AssignmentId,
        got: AssignmentId,
    },
    #[error("environment id mismatch: expected `{expected}`, got `{got}`")]
    EnvironmentMismatch {
        expected: EnvironmentId,
        got: EnvironmentId,
    },
    #[error("commit mismatch: expected `{expected}`, got `{got}`")]
    CommitMismatch {
        expected: GitObjectId,
        got: GitObjectId,
    },
    #[error("side mismatch: expected `{expected:?}`, got `{got:?}`")]
    SideMismatch {
        expected: SourceSide,
        got: SourceSide,
    },
    #[error("input digest mismatch: expected `{expected}`, got `{got}`")]
    InputDigestMismatch {
        expected: Sha256Digest,
        got: Sha256Digest,
    },
    #[error("profile mismatch: expected `{expected}`, got `{got}`")]
    ProfileMismatch { expected: String, got: String },
    #[error("scenario mismatch: expected `{expected}`, got `{got}`")]
    ScenarioMismatch { expected: String, got: String },
    #[error("assignment lease expired at {lease_until} (now {now})")]
    LeaseExpired { lease_until: i64, now: i64 },
    #[error("assignment deadline {deadline} exceeded (now {now})")]
    DeadlineExceeded { deadline: i64, now: i64 },
    #[error("result payload size {size} bytes exceeds limit {max_bytes} bytes")]
    PayloadTooLarge { size: usize, max_bytes: usize },
    #[error("control-plane secret or forbidden credential key `{0}` detected")]
    SecretLeakDetected(String),
}
