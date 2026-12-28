//! Fenced check assignment settlement, failure recording, cancellation, and reaping.

use sqlx::{Any, Row, Transaction};
use sych_core::runtime_dispatch::{
    AssignmentResultEnvelope, EvidenceRejection, ResultValidationContext,
    validate_assignment_result,
};
use sych_core::{AssignmentId, Timestamp, WorkerId};

use crate::{Storage, StorageError};

use super::assignments::{decode_assignment, run_is_current};
use super::workers::decode_worker;
use super::{FailAssignment, FailAssignmentOutcome, ReapAssignmentsReport, SubmitResultOutcome};

/// Cancels all active (`QUEUED` or `CLAIMED`) assignments of `run_id`, bumping `lease_epoch`
/// so in-flight workers cannot submit results after cancellation or superseding.
pub(crate) async fn cancel_assignments_for_run(
    tx: &mut Transaction<'_, Any>,
    run_id: &str,
    reason: &str,
    at: i64,
) -> Result<u64, StorageError> {
    let done = sqlx::query(
        "UPDATE check_assignments
         SET state = 'CANCELLED', worker_id = NULL, lease_epoch = lease_epoch + 1,
             lease_until = NULL, error = $1, finished_at = $2
         WHERE run_id = $3 AND state IN ('QUEUED', 'CLAIMED')",
    )
    .bind(reason)
    .bind(at)
    .bind(run_id)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected())
}

impl Storage {
    /// Validates and atomically accepts at most one result envelope per assignment.
    /// Late, duplicate, mismatched, revoked, or superseded workers are rejected without
    /// modifying accepted or newer evidence.
    pub async fn submit_assignment_result(
        &self,
        tenant_id: &str,
        worker_id: WorkerId,
        envelope: &AssignmentResultEnvelope,
        max_result_bytes: usize,
        now: Timestamp,
    ) -> Result<SubmitResultOutcome, StorageError> {
        let at = now.as_second();
        let mut tx = self.write().await?;
        let worker_row = sqlx::query(
            "SELECT id, tenant_id, name, profiles_json, platforms_json, capacity,
                    state, last_heartbeat_at, created_by, created_at,
                    revoked_at, revoked_by, revoked_reason
             FROM execution_workers WHERE id = $1 AND tenant_id = $2",
        )
        .bind(worker_id.to_string())
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(worker_row) = worker_row else {
            tx.commit().await?;
            return Ok(SubmitResultOutcome::NotFound);
        };
        let worker = decode_worker(&worker_row)?;

        let assign_row = sqlx::query(
            "SELECT id, tenant_id, access_scope, run_id, change_id, generation,
                parent_job_id, parent_lease_epoch, side, commit_oid, scenario_id, profile_name,
                platform, environment_id, input_digest, seed, state, worker_id, lease_epoch,
                lease_until, deadline, attempts, max_attempts, error, created_at, finished_at
             FROM check_assignments WHERE id = $1 AND tenant_id = $2",
        )
        .bind(envelope.assignment_id.to_string())
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(assign_row) = assign_row else {
            tx.commit().await?;
            return Ok(SubmitResultOutcome::NotFound);
        };
        let assignment = decode_assignment(&assign_row)?;

        let current_generation: Option<u64> = match assignment.change_id {
            Some(change_id) => {
                let g: Option<i64> =
                    sqlx::query_scalar("SELECT desired_generation FROM changes WHERE id = $1")
                        .bind(change_id)
                        .fetch_optional(&mut *tx)
                        .await?;
                g.and_then(|v| u64::try_from(v).ok())
            }
            None => None,
        };
        if !run_is_current(
            &mut tx,
            &assignment.run_id.to_string(),
            assignment.generation,
        )
        .await?
        {
            tx.commit().await?;
            return Ok(SubmitResultOutcome::Rejected(
                EvidenceRejection::StaleGeneration {
                    current: current_generation.unwrap_or(assignment.generation),
                    got: envelope.generation,
                },
            ));
        }

        let ctx = ResultValidationContext {
            assignment: &assignment,
            worker: &worker,
            envelope,
            current_generation,
            max_result_bytes,
            now: at,
        };
        if let Err(rejection) = validate_assignment_result(&ctx) {
            tx.commit().await?;
            return Ok(SubmitResultOutcome::Rejected(rejection));
        }

        let result_json = serde_json::to_string(envelope)?;
        let updated = sqlx::query(
            "UPDATE check_assignments
             SET state = 'ACCEPTED', result_json = $1, finished_at = $2, error = NULL
             WHERE id = $3 AND tenant_id = $4 AND state = 'CLAIMED'
               AND worker_id = $5 AND lease_epoch = $6",
        )
        .bind(&result_json)
        .bind(at)
        .bind(assignment.assignment_id.to_string())
        .bind(tenant_id)
        .bind(worker_id.to_string())
        .bind(envelope.lease_epoch)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        if updated.rows_affected() == 1 {
            Ok(SubmitResultOutcome::Accepted)
        } else {
            Ok(SubmitResultOutcome::Rejected(
                EvidenceRejection::NotClaimed(assignment.state),
            ))
        }
    }

    /// Records a worker-reported failure on a claimed assignment; retries up to `max_attempts`
    /// while `retryable` and before `deadline`.
    pub async fn fail_assignment(
        &self,
        fail: &FailAssignment<'_>,
        now: Timestamp,
    ) -> Result<FailAssignmentOutcome, StorageError> {
        let at = now.as_second();
        let mut tx = self.write().await?;
        let row = sqlx::query(
            "SELECT attempts, max_attempts, deadline FROM check_assignments
             WHERE id = $1 AND tenant_id = $2 AND worker_id = $3
               AND lease_epoch = $4 AND state = 'CLAIMED'",
        )
        .bind(fail.assignment_id.to_string())
        .bind(fail.tenant_id)
        .bind(fail.worker_id.to_string())
        .bind(fail.lease_epoch)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(FailAssignmentOutcome {
                recorded: false,
                requeued: false,
            });
        };
        let attempts: i64 = row.get(0);
        let max_attempts: i64 = row.get(1);
        let deadline: i64 = row.get(2);
        let requeue = fail.retryable && attempts < max_attempts && at < deadline;
        if requeue {
            sqlx::query(
                "UPDATE check_assignments
                 SET state = 'QUEUED', worker_id = NULL, lease_epoch = lease_epoch + 1,
                     lease_until = NULL, error = $1
                 WHERE id = $2 AND tenant_id = $3 AND worker_id = $4
                   AND lease_epoch = $5 AND state = 'CLAIMED'",
            )
            .bind(fail.error)
            .bind(fail.assignment_id.to_string())
            .bind(fail.tenant_id)
            .bind(fail.worker_id.to_string())
            .bind(fail.lease_epoch)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "UPDATE check_assignments
                 SET state = 'FAILED', worker_id = NULL, lease_epoch = lease_epoch + 1,
                     lease_until = NULL, error = $1, finished_at = $2
                 WHERE id = $3 AND tenant_id = $4 AND worker_id = $5
                   AND lease_epoch = $6 AND state = 'CLAIMED'",
            )
            .bind(fail.error)
            .bind(at)
            .bind(fail.assignment_id.to_string())
            .bind(fail.tenant_id)
            .bind(fail.worker_id.to_string())
            .bind(fail.lease_epoch)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(FailAssignmentOutcome {
            recorded: true,
            requeued: requeue,
        })
    }

    /// Reaps expired assignment leases (requeuing when attempts and deadline allow, otherwise
    /// expiring) and marks expired clean environment templates as `EXPIRED`.
    pub async fn reap_assignments(
        &self,
        now: Timestamp,
    ) -> Result<ReapAssignmentsReport, StorageError> {
        let at = now.as_second();
        let mut tx = self.write().await?;
        let expired_deadline = sqlx::query(
            "UPDATE check_assignments
             SET state = 'EXPIRED', worker_id = NULL, lease_epoch = lease_epoch + 1,
                 lease_until = NULL, error = coalesce(error, 'assignment deadline exceeded'),
                 finished_at = $1
             WHERE state IN ('QUEUED', 'CLAIMED') AND deadline <= $2",
        )
        .bind(at)
        .bind(at)
        .execute(&mut *tx)
        .await?;

        let expired_attempts = sqlx::query(
            "UPDATE check_assignments
             SET state = 'EXPIRED', worker_id = NULL, lease_epoch = lease_epoch + 1,
                 lease_until = NULL, error = 'worker lease expired; max attempts exhausted',
                 finished_at = $1
             WHERE state = 'CLAIMED' AND lease_until < $2 AND attempts >= max_attempts",
        )
        .bind(at)
        .bind(at)
        .execute(&mut *tx)
        .await?;

        let requeued = sqlx::query(
            "UPDATE check_assignments
             SET state = 'QUEUED', worker_id = NULL, lease_epoch = lease_epoch + 1,
                 lease_until = NULL, error = 'worker lease expired'
             WHERE state = 'CLAIMED' AND lease_until < $1",
        )
        .bind(at)
        .execute(&mut *tx)
        .await?;

        let expired_templates = sqlx::query(
            "UPDATE runtime_environment_templates SET state = 'EXPIRED'
             WHERE state = 'READY' AND expires_at <= $1",
        )
        .bind(at)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(ReapAssignmentsReport {
            requeued: requeued.rows_affected(),
            expired_assignments: expired_deadline.rows_affected()
                + expired_attempts.rows_affected(),
            expired_templates: expired_templates.rows_affected(),
        })
    }

    /// Explicitly cancels one assignment (for cooperative run cancellation).
    pub async fn cancel_assignment(
        &self,
        tenant_id: &str,
        assignment_id: AssignmentId,
        reason: &str,
        now: Timestamp,
    ) -> Result<bool, StorageError> {
        let at = now.as_second();
        let mut tx = self.write().await?;
        let done = sqlx::query(
            "UPDATE check_assignments
             SET state = 'CANCELLED', worker_id = NULL, lease_epoch = lease_epoch + 1,
                 lease_until = NULL, error = $1, finished_at = $2
             WHERE id = $3 AND tenant_id = $4 AND state IN ('QUEUED', 'CLAIMED')",
        )
        .bind(reason)
        .bind(at)
        .bind(assignment_id.to_string())
        .bind(tenant_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }
}
