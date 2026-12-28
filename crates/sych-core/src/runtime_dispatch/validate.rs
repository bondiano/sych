//! Pure acceptance validation, incompatible-environment refusal, control-plane secret guards,
//! and redaction for remote check assignments (`#372`).

use crate::{CiGap, EnvironmentId, Redactor, holds_secret};

use super::{
    AssignmentPayload, AssignmentResultEnvelope, AssignmentState, CheckAssignment, DispatchGapCode,
    EvidenceRejection, WorkerRegistration, WorkerStatus,
};

/// Inputs to [`validate_assignment_result`].
pub struct ResultValidationContext<'a> {
    pub assignment: &'a CheckAssignment,
    pub worker: &'a WorkerRegistration,
    pub envelope: &'a AssignmentResultEnvelope,
    /// Current desired generation of the change (when bound to a change).
    pub current_generation: Option<u64>,
    pub max_result_bytes: usize,
    pub now: i64,
}

/// Pure acceptance validator verifying worker-returned evidence against the exact dispatched
/// assignment, active lease fence, current generation, worker status, and size limits.
pub fn validate_assignment_result(
    ctx: &ResultValidationContext<'_>,
) -> Result<(), EvidenceRejection> {
    let a = ctx.assignment;
    let w = ctx.worker;
    let e = ctx.envelope;

    if w.tenant_id != a.tenant_id {
        return Err(EvidenceRejection::TenantMismatch {
            worker_tenant: w.tenant_id.clone(),
            assignment_tenant: a.tenant_id.clone(),
        });
    }

    if w.status == WorkerStatus::Revoked {
        return Err(EvidenceRejection::WorkerRevoked(w.worker_id));
    }

    if a.state != AssignmentState::Claimed {
        return Err(EvidenceRejection::NotClaimed(a.state));
    }

    if a.worker_id != Some(w.worker_id) || e.worker_id != w.worker_id {
        return Err(EvidenceRejection::WorkerMismatch {
            expected: a.worker_id,
            got: e.worker_id,
        });
    }

    if e.assignment_id != a.assignment_id {
        return Err(EvidenceRejection::AssignmentIdMismatch {
            expected: a.assignment_id,
            got: e.assignment_id,
        });
    }

    if e.lease_epoch != a.lease_epoch {
        return Err(EvidenceRejection::StaleLeaseEpoch {
            expected: a.lease_epoch,
            got: e.lease_epoch,
        });
    }

    if let Some(lease_until) = a.lease_until
        && ctx.now > lease_until
    {
        return Err(EvidenceRejection::LeaseExpired {
            lease_until,
            now: ctx.now,
        });
    }

    if ctx.now > a.deadline {
        return Err(EvidenceRejection::DeadlineExceeded {
            deadline: a.deadline,
            now: ctx.now,
        });
    }

    let expected_gen = ctx.current_generation.unwrap_or(a.generation);
    if e.generation != a.generation || a.generation != expected_gen {
        return Err(EvidenceRejection::StaleGeneration {
            current: expected_gen,
            got: e.generation,
        });
    }

    if e.environment_id != a.environment_id {
        return Err(EvidenceRejection::EnvironmentMismatch {
            expected: a.environment_id.clone(),
            got: e.environment_id.clone(),
        });
    }

    if e.commit_oid != a.commit_oid {
        return Err(EvidenceRejection::CommitMismatch {
            expected: a.commit_oid.clone(),
            got: e.commit_oid.clone(),
        });
    }

    if e.side != a.side {
        return Err(EvidenceRejection::SideMismatch {
            expected: a.side,
            got: e.side,
        });
    }

    if e.input_digest != a.input_digest {
        return Err(EvidenceRejection::InputDigestMismatch {
            expected: a.input_digest.clone(),
            got: e.input_digest.clone(),
        });
    }

    if e.profile_name != a.profile_name {
        return Err(EvidenceRejection::ProfileMismatch {
            expected: a.profile_name.clone(),
            got: e.profile_name.clone(),
        });
    }

    if e.scenario_id != a.scenario_id {
        return Err(EvidenceRejection::ScenarioMismatch {
            expected: a.scenario_id.clone(),
            got: e.scenario_id.clone(),
        });
    }

    let size = e.stdout.len() + e.exit.as_deref().map_or(0, str::len);
    if size > ctx.max_result_bytes {
        return Err(EvidenceRejection::PayloadTooLarge {
            size,
            max_bytes: ctx.max_result_bytes,
        });
    }

    Ok(())
}

/// Refuses comparison whenever base and head environments do not share an identical
/// [`EnvironmentId`], returning an explicit [`CiGap`] with code `ENVIRONMENT_INCOMPATIBLE`.
pub fn verify_comparable_environments(
    base_env: &EnvironmentId,
    head_env: &EnvironmentId,
    report_label: &str,
) -> Result<(), CiGap> {
    if base_env == head_env {
        return Ok(());
    }

    Err(DispatchGapCode::EnvironmentIncompatible.into_gap(
        report_label,
        format!(
            "cannot compare incompatible environments: diff_base `{base_env}` != head `{head_env}`"
        ),
    ))
}

/// Environment-variable prefixes and fragments that belong strictly to the control plane and
/// must never be forwarded to isolated execution workers.
const FORBIDDEN_ENV_FRAGMENTS: &[&str] = &[
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "WEBHOOK_SECRET",
    "PRIVATE_KEY",
    "CLIENT_SECRET",
    "OPENROUTER",
    "ANTHROPIC",
    "OPENAI",
    "API_KEY",
    "SLACK_SIGNING",
    "DATABASE_URL",
    "POSTGRES",
    "PASSWORD",
    "BEARER",
    "SYCH_WORKER_TOKEN",
];

/// Verifies that an [`AssignmentPayload`] contains no control-plane credential keys or
/// secret-shaped values before dispatch.
pub fn assert_no_control_plane_secrets(
    payload: &AssignmentPayload,
    redactor: &Redactor,
) -> Result<(), EvidenceRejection> {
    for (key, value) in &payload.env {
        let upper = key.to_ascii_uppercase();
        if FORBIDDEN_ENV_FRAGMENTS.iter().any(|f| upper.contains(f)) {
            return Err(EvidenceRejection::SecretLeakDetected(key.clone()));
        }

        if holds_secret(value) || redactor.redact(value) != value.as_str() {
            return Err(EvidenceRejection::SecretLeakDetected(key.clone()));
        }
    }
    for arg in &payload.argv {
        if holds_secret(arg) || redactor.redact(arg) != arg.as_str() {
            return Err(EvidenceRejection::SecretLeakDetected("argv".into()));
        }
    }
    Ok(())
}

/// Redacts worker-returned stdout and exit lines with `redactor` before acceptance/storage.
#[must_use]
pub fn redact_result_envelope(
    mut envelope: AssignmentResultEnvelope,
    redactor: &Redactor,
) -> AssignmentResultEnvelope {
    envelope.stdout = redactor.redact(&envelope.stdout).into_owned();
    envelope.exit = envelope
        .exit
        .as_deref()
        .map(|s| redactor.redact(s).into_owned());
    envelope
}
