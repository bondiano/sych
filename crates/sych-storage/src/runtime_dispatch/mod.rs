//! Durable storage for isolated execution workers, scoped clean environment templates, and
//! fenced remote check assignments (`#372`).

mod assignments;
mod assignments_settle;
mod templates;
mod workers;

use sych_core::runtime_dispatch::{
    AssignmentPayload, AssignmentResultEnvelope, CheckAssignment, EvidenceRejection,
    WorkerRegistration,
};
use sych_core::{
    AssignmentId, EnvironmentId, GitObjectId, RunId, Sha256Digest, SourceSide, WorkerId,
};

pub(crate) use assignments_settle::cancel_assignments_for_run;

/// Registration inputs for a new isolated execution worker.
#[derive(Debug, Clone)]
pub struct NewWorker<'a> {
    pub tenant_id: &'a str,
    pub name: &'a str,
    pub token_sha256: &'a str,
    pub profiles: &'a [String],
    pub platforms: &'a [String],
    pub capacity: u32,
    pub created_by: &'a str,
}

/// Inputs for recording or reusing a clean scoped environment template.
#[derive(Debug, Clone)]
pub struct UpsertTemplate<'a> {
    pub tenant_id: &'a str,
    pub access_scope: &'a str,
    pub environment_id: &'a EnvironmentId,
    pub profile_name: &'a str,
    pub recipe_name: &'a str,
    pub platform: &'a str,
    pub image: &'a str,
    pub seed: Option<&'a str>,
    pub prep_duration_ms: u64,
    pub ttl_seconds: u32,
}

/// Inputs for enqueuing a bounded, fenced remote check assignment.
#[derive(Debug, Clone)]
pub struct NewAssignment<'a> {
    pub tenant_id: &'a str,
    pub access_scope: &'a str,
    pub run_id: RunId,
    pub change_id: Option<i64>,
    pub generation: u64,
    pub parent_job_id: Option<i64>,
    pub parent_lease_epoch: i64,
    pub side: SourceSide,
    pub commit_oid: &'a GitObjectId,
    pub scenario_id: &'a str,
    pub profile_name: &'a str,
    pub platform: &'a str,
    pub environment_id: &'a EnvironmentId,
    pub input_digest: &'a Sha256Digest,
    pub seed: Option<&'a str>,
    pub payload: &'a AssignmentPayload,
    pub deadline: i64,
    pub max_attempts: u32,
    pub max_concurrent_per_tenant: u32,
    pub max_dispatches_per_run: u32,
}

/// Outcome of attempting to enqueue a remote check assignment under tenant and run quotas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnqueueAssignmentOutcome {
    Enqueued(Box<CheckAssignment>),
    TenantQuotaExceeded { active: u64, limit: u32 },
    RunQuotaExceeded { dispatched: u64, limit: u32 },
    RunInactiveOrStale,
}

/// Inputs for reporting a worker failure on one claimed assignment.
#[derive(Debug, Clone)]
pub struct FailAssignment<'a> {
    pub tenant_id: &'a str,
    pub assignment_id: AssignmentId,
    pub worker_id: WorkerId,
    pub lease_epoch: i64,
    pub error: &'a str,
    pub retryable: bool,
}

/// Claimed assignment and its secret-free execution payload handed to a worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedAssignmentRow {
    pub assignment: CheckAssignment,
    pub payload: AssignmentPayload,
}

/// Outcome of submitting a worker result envelope for one claimed assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitResultOutcome {
    Accepted,
    Rejected(EvidenceRejection),
    NotFound,
}

/// Outcome of reporting a failure on one claimed assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailAssignmentOutcome {
    pub recorded: bool,
    pub requeued: bool,
}

/// Summary of one assignment and template reaping pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReapAssignmentsReport {
    pub requeued: u64,
    pub expired_assignments: u64,
    pub expired_templates: u64,
}

/// Outcome of revoking a worker and reclaiming its active assignment leases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeWorkerOutcome {
    pub worker: WorkerRegistration,
    pub reclaimed_assignments: u64,
}

/// Saved assignment record together with its accepted result envelope when present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssignmentSnapshot {
    pub assignment: CheckAssignment,
    pub result: Option<AssignmentResultEnvelope>,
}

pub(super) fn side_to_db(side: SourceSide) -> &'static str {
    match side {
        SourceSide::DiffBase => "DIFF_BASE",
        SourceSide::Head => "HEAD",
        SourceSide::TargetTip => "TARGET_TIP",
    }
}

pub(super) fn parse_side(raw: &str) -> Option<SourceSide> {
    match raw {
        "DIFF_BASE" => Some(SourceSide::DiffBase),
        "HEAD" => Some(SourceSide::Head),
        "TARGET_TIP" => Some(SourceSide::TargetTip),
        _ => None,
    }
}

pub(super) fn parse_worker_id(raw: &str) -> Result<WorkerId, crate::StorageError> {
    raw.parse()
        .map(WorkerId)
        .map_err(|_| crate::StorageError::Corrupt(format!("worker id `{raw}`")))
}

pub(super) fn parse_assignment_id(raw: &str) -> Result<AssignmentId, crate::StorageError> {
    raw.parse()
        .map(AssignmentId)
        .map_err(|_| crate::StorageError::Corrupt(format!("assignment id `{raw}`")))
}
