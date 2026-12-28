//! Fenced check assignments: tenant/run quota admission, capability-matched claiming,
//! lease renewal, and read queries.

use sqlx::any::AnyRow;
use sqlx::{Any, Row, Transaction};
use sych_core::runtime_dispatch::{
    AssignmentPayload, AssignmentResultEnvelope, AssignmentState, CheckAssignment, WorkerStatus,
};
use sych_core::{
    AssignmentId, EnvironmentId, GitObjectId, RunId, SchemaVersion, Sha256Digest, Timestamp,
    WorkerId,
};

use crate::{Storage, StorageError};

use super::workers::decode_worker;
use super::{
    AssignmentSnapshot, ClaimedAssignmentRow, EnqueueAssignmentOutcome, NewAssignment,
    parse_assignment_id, parse_side, parse_worker_id, side_to_db,
};

macro_rules! assignment_select {
    ($extra_cols:literal, $where:literal) => {
        concat!(
            "SELECT id, tenant_id, access_scope, run_id, change_id, generation,
                parent_job_id, parent_lease_epoch, side, commit_oid, scenario_id, profile_name,
                platform, environment_id, input_digest, seed, state, worker_id, lease_epoch,
                lease_until, deadline, attempts, max_attempts, error, created_at, finished_at",
            $extra_cols,
            " FROM check_assignments ",
            $where
        )
    };
}

pub(super) fn decode_assignment(row: &AnyRow) -> Result<CheckAssignment, StorageError> {
    let id_raw: String = row.get(0);
    let run_raw: String = row.get(3);
    let side_raw: String = row.get(8);
    let commit_raw: String = row.get(9);
    let env_raw: String = row.get(13);
    let input_raw: String = row.get(14);
    let state_raw: String = row.get(16);
    let worker_raw: Option<String> = row.get(17);

    let side = parse_side(&side_raw)
        .ok_or_else(|| StorageError::Corrupt(format!("assignment side `{side_raw}`")))?;
    let state = AssignmentState::parse_stored(&state_raw)
        .ok_or_else(|| StorageError::Corrupt(format!("assignment state `{state_raw}`")))?;
    let commit_oid: GitObjectId = commit_raw
        .parse()
        .map_err(|_| StorageError::Corrupt(format!("commit oid `{commit_raw}`")))?;
    let environment_id: EnvironmentId = env_raw
        .parse()
        .map_err(|_| StorageError::Corrupt(format!("environment id `{env_raw}`")))?;
    let input_digest: Sha256Digest = input_raw
        .parse()
        .map_err(|_| StorageError::Corrupt(format!("input digest `{input_raw}`")))?;
    let run_id = RunId(
        run_raw
            .parse()
            .map_err(|_| StorageError::Corrupt(format!("run id `{run_raw}`")))?,
    );
    let worker_id = worker_raw.as_deref().map(parse_worker_id).transpose()?;

    Ok(CheckAssignment {
        schema_version: SchemaVersion,
        assignment_id: parse_assignment_id(&id_raw)?,
        tenant_id: row.get(1),
        access_scope: row.get(2),
        run_id,
        change_id: row.get(4),
        generation: u64::try_from(row.get::<i64, _>(5)).unwrap_or(0),
        parent_job_id: row.get(6),
        parent_lease_epoch: row.get(7),
        side,
        commit_oid,
        scenario_id: row.get(10),
        profile_name: row.get(11),
        platform: row.get(12),
        environment_id,
        input_digest,
        seed: row.get(15),
        state,
        worker_id,
        lease_epoch: row.get(18),
        lease_until: row.get(19),
        deadline: row.get(20),
        attempts: u32::try_from(row.get::<i64, _>(21)).unwrap_or(0),
        max_attempts: u32::try_from(row.get::<i64, _>(22)).unwrap_or(0),
        error: row.get(23),
        created_at: row.get(24),
        finished_at: row.get(25),
    })
}

pub(super) async fn run_is_current(
    tx: &mut Transaction<'_, Any>,
    run_id: &str,
    generation: u64,
) -> Result<bool, StorageError> {
    let row = sqlx::query(
        "SELECT r.state, r.mode, r.change_id, c.desired_generation
         FROM runs r LEFT JOIN changes c ON c.id = r.change_id
         WHERE r.id = $1",
    )
    .bind(run_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(r) = row else {
        return Ok(false);
    };
    let state: String = r.get(0);
    if !matches!(state.as_str(), "QUEUED" | "WAITING_EVIDENCE" | "RUNNING") {
        return Ok(false);
    }

    let mode: String = r.get(1);
    let desired: Option<i64> = r.get(3);
    if mode != "PLAYGROUND"
        && let Some(desired_gen) = desired
        && u64::try_from(desired_gen).ok() != Some(generation)
    {
        return Ok(false);
    }

    Ok(true)
}

async fn select_claimable_candidate(
    tx: &mut Transaction<'_, Any>,
    tenant_id: &str,
    worker_id: WorkerId,
    at: i64,
) -> Result<Option<(String, String)>, StorageError> {
    let worker_row = sqlx::query(
        "SELECT id, tenant_id, name, profiles_json, platforms_json, capacity,
                state, last_heartbeat_at, created_by, created_at,
                revoked_at, revoked_by, revoked_reason
         FROM execution_workers WHERE id = $1 AND tenant_id = $2",
    )
    .bind(worker_id.to_string())
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(worker_row) = worker_row else {
        return Ok(None);
    };
    let worker = decode_worker(&worker_row)?;
    if worker.status != WorkerStatus::Active || worker.capacity == 0 {
        return Ok(None);
    }

    let claimed_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM check_assignments
         WHERE worker_id = $1 AND tenant_id = $2 AND state = 'CLAIMED'",
    )
    .bind(worker_id.to_string())
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await?;
    if u64::try_from(claimed_count).unwrap_or(0) >= u64::from(worker.capacity) {
        return Ok(None);
    }

    let candidates = sqlx::query(
        "SELECT id, run_id, generation, profile_name, platform, payload_json
         FROM check_assignments
         WHERE tenant_id = $1 AND state = 'QUEUED' AND deadline > $2
         ORDER BY created_at ASC, id ASC",
    )
    .bind(tenant_id)
    .bind(at)
    .fetch_all(&mut **tx)
    .await?;
    for row in candidates {
        let id: String = row.get(0);
        let run_id: String = row.get(1);
        let generation = u64::try_from(row.get::<i64, _>(2)).unwrap_or(0);
        let profile: String = row.get(3);
        let platform: String = row.get(4);
        let payload_json: String = row.get(5);
        if !worker.profiles.contains(&profile) {
            continue;
        }

        if !worker.platforms.is_empty() && !worker.platforms.contains(&platform) {
            continue;
        }

        if !run_is_current(tx, &run_id, generation).await? {
            continue;
        }

        return Ok(Some((id, payload_json)));
    }
    Ok(None)
}

impl Storage {
    /// Atomically checks run/generation validity and tenant/run quotas before enqueuing one
    /// bounded check assignment.
    pub async fn enqueue_assignment(
        &self,
        new: &NewAssignment<'_>,
        now: Timestamp,
    ) -> Result<EnqueueAssignmentOutcome, StorageError> {
        let at = now.as_second();
        let run_id_str = new.run_id.to_string();
        let payload_json = serde_json::to_string(new.payload)?;
        let mut tx = self.write().await?;

        if !run_is_current(&mut tx, &run_id_str, new.generation).await? {
            tx.commit().await?;
            return Ok(EnqueueAssignmentOutcome::RunInactiveOrStale);
        }

        let active_tenant: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM check_assignments
             WHERE tenant_id = $1 AND state IN ('QUEUED', 'CLAIMED')",
        )
        .bind(new.tenant_id)
        .fetch_one(&mut *tx)
        .await?;
        let active_u64 = u64::try_from(active_tenant).unwrap_or(0);
        if active_u64 >= u64::from(new.max_concurrent_per_tenant) {
            tx.commit().await?;
            return Ok(EnqueueAssignmentOutcome::TenantQuotaExceeded {
                active: active_u64,
                limit: new.max_concurrent_per_tenant,
            });
        }

        let run_dispatched: i64 =
            sqlx::query_scalar("SELECT count(*) FROM check_assignments WHERE run_id = $1")
                .bind(&run_id_str)
                .fetch_one(&mut *tx)
                .await?;
        let dispatched_u64 = u64::try_from(run_dispatched).unwrap_or(0);
        if dispatched_u64 >= u64::from(new.max_dispatches_per_run) {
            tx.commit().await?;
            return Ok(EnqueueAssignmentOutcome::RunQuotaExceeded {
                dispatched: dispatched_u64,
                limit: new.max_dispatches_per_run,
            });
        }

        let assignment_id = AssignmentId::new_v7();
        sqlx::query(
            "INSERT INTO check_assignments (
                 id, tenant_id, access_scope, run_id, change_id, generation,
                 parent_job_id, parent_lease_epoch, side, commit_oid, scenario_id,
                 profile_name, platform, environment_id, input_digest, seed,
                 payload_json, state, worker_id, lease_epoch, lease_until,
                 deadline, attempts, max_attempts, created_at
             ) VALUES (
                 $1, $2, $3, $4, $5, $6,
                 $7, $8, $9, $10, $11,
                 $12, $13, $14, $15, $16,
                 $17, 'QUEUED', NULL, 0, NULL,
                 $18, 0, $19, $20
             )",
        )
        .bind(assignment_id.to_string())
        .bind(new.tenant_id)
        .bind(new.access_scope)
        .bind(&run_id_str)
        .bind(new.change_id)
        .bind(i64::try_from(new.generation).unwrap_or(i64::MAX))
        .bind(new.parent_job_id)
        .bind(new.parent_lease_epoch)
        .bind(side_to_db(new.side))
        .bind(new.commit_oid.to_string())
        .bind(new.scenario_id)
        .bind(new.profile_name)
        .bind(new.platform)
        .bind(new.environment_id.to_string())
        .bind(new.input_digest.to_string())
        .bind(new.seed)
        .bind(&payload_json)
        .bind(new.deadline)
        .bind(i64::from(new.max_attempts))
        .bind(at)
        .execute(&mut *tx)
        .await?;

        let row = sqlx::query(assignment_select!("", "WHERE id = $1"))
            .bind(assignment_id.to_string())
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(EnqueueAssignmentOutcome::Enqueued(Box::new(
            decode_assignment(&row)?,
        )))
    }

    /// Claims the oldest matching queued assignment for `worker_id` within `tenant_id`,
    /// enforcing `ACTIVE` status, worker capacity, supported profiles/platforms, deadline, and
    /// active parent run/generation.
    pub async fn claim_assignment(
        &self,
        tenant_id: &str,
        worker_id: WorkerId,
        lease_seconds: i64,
        now: Timestamp,
    ) -> Result<Option<ClaimedAssignmentRow>, StorageError> {
        let at = now.as_second();
        let mut tx = self.write().await?;
        let Some((assignment_id, payload_json)) =
            select_claimable_candidate(&mut tx, tenant_id, worker_id, at).await?
        else {
            tx.commit().await?;
            return Ok(None);
        };

        let lease_until = (at + lease_seconds).min(
            sqlx::query_scalar::<_, i64>("SELECT deadline FROM check_assignments WHERE id = $1")
                .bind(&assignment_id)
                .fetch_one(&mut *tx)
                .await?,
        );
        let updated = sqlx::query(
            "UPDATE check_assignments
             SET state = 'CLAIMED', worker_id = $1, lease_epoch = lease_epoch + 1,
                 lease_until = $2, attempts = attempts + 1
             WHERE id = $3 AND tenant_id = $4 AND state = 'QUEUED'",
        )
        .bind(worker_id.to_string())
        .bind(lease_until)
        .bind(&assignment_id)
        .bind(tenant_id)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            tx.commit().await?;
            return Ok(None);
        }

        let row = sqlx::query(assignment_select!("", "WHERE id = $1"))
            .bind(&assignment_id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;

        let assignment = decode_assignment(&row)?;
        let payload: AssignmentPayload = serde_json::from_str(&payload_json)?;
        Ok(Some(ClaimedAssignmentRow {
            assignment,
            payload,
        }))
    }

    /// Renews a claimed assignment's lease when the worker is not revoked, the fence matches,
    /// and the parent run/generation remain active.
    pub async fn renew_assignment_lease(
        &self,
        tenant_id: &str,
        assignment_id: AssignmentId,
        worker_id: WorkerId,
        lease_epoch: i64,
        lease_seconds: i64,
        now: Timestamp,
    ) -> Result<Option<i64>, StorageError> {
        let at = now.as_second();
        let mut tx = self.write().await?;
        let worker_state: Option<String> = sqlx::query_scalar(
            "SELECT state FROM execution_workers WHERE id = $1 AND tenant_id = $2",
        )
        .bind(worker_id.to_string())
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?;
        if !matches!(worker_state.as_deref(), Some("ACTIVE" | "DRAINING")) {
            tx.commit().await?;
            return Ok(None);
        }

        let meta = sqlx::query(
            "SELECT run_id, generation, deadline FROM check_assignments
             WHERE id = $1 AND tenant_id = $2 AND worker_id = $3
               AND lease_epoch = $4 AND state = 'CLAIMED' AND lease_until >= $5 AND deadline > $5",
        )
        .bind(assignment_id.to_string())
        .bind(tenant_id)
        .bind(worker_id.to_string())
        .bind(lease_epoch)
        .bind(at)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(meta) = meta else {
            tx.commit().await?;
            return Ok(None);
        };
        let run_id: String = meta.get(0);
        let generation = u64::try_from(meta.get::<i64, _>(1)).unwrap_or(0);
        let deadline: i64 = meta.get(2);
        if !run_is_current(&mut tx, &run_id, generation).await? {
            tx.commit().await?;
            return Ok(None);
        }

        let next_until = (at + lease_seconds).min(deadline);
        let updated = sqlx::query(
            "UPDATE check_assignments SET lease_until = $1
             WHERE id = $2 AND tenant_id = $3 AND worker_id = $4
               AND lease_epoch = $5 AND state = 'CLAIMED'",
        )
        .bind(next_until)
        .bind(assignment_id.to_string())
        .bind(tenant_id)
        .bind(worker_id.to_string())
        .bind(lease_epoch)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((updated.rows_affected() == 1).then_some(next_until))
    }

    /// Reads one assignment and its accepted result envelope strictly within `tenant_id`.
    pub async fn get_assignment(
        &self,
        tenant_id: &str,
        assignment_id: AssignmentId,
    ) -> Result<Option<AssignmentSnapshot>, StorageError> {
        let row = sqlx::query(assignment_select!(
            ", result_json",
            "WHERE id = $1 AND tenant_id = $2"
        ))
        .bind(assignment_id.to_string())
        .bind(tenant_id)
        .fetch_optional(self.pool())
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let assignment = decode_assignment(&row)?;
        let result_json: Option<String> = row.get(26);
        let result = result_json
            .as_deref()
            .map(serde_json::from_str::<AssignmentResultEnvelope>)
            .transpose()?;
        Ok(Some(AssignmentSnapshot { assignment, result }))
    }

    /// Lists assignments of `tenant_id`, optionally filtered by `run_id`, newest first.
    pub async fn list_assignments(
        &self,
        tenant_id: &str,
        run_id: Option<RunId>,
    ) -> Result<Vec<CheckAssignment>, StorageError> {
        let rows = sqlx::query(assignment_select!(
            "",
            "WHERE tenant_id = $1 AND (CAST($2 AS TEXT) IS NULL OR run_id = $2)
             ORDER BY created_at DESC, id DESC LIMIT 200"
        ))
        .bind(tenant_id)
        .bind(run_id.map(|r| r.to_string()))
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(decode_assignment).collect()
    }

    /// Returns whether `tenant_id` has at least one `ACTIVE` worker with a fresh heartbeat
    /// advertising `profile_name` and `platform`.
    pub async fn has_matching_active_worker(
        &self,
        tenant_id: &str,
        profile_name: &str,
        platform: &str,
        min_heartbeat_at: i64,
    ) -> Result<bool, StorageError> {
        let rows = sqlx::query(
            "SELECT profiles_json, platforms_json FROM execution_workers
             WHERE tenant_id = $1 AND state = 'ACTIVE' AND capacity > 0
               AND last_heartbeat_at >= $2",
        )
        .bind(tenant_id)
        .bind(min_heartbeat_at)
        .fetch_all(self.pool())
        .await?;
        for row in rows {
            let profiles: Vec<String> = serde_json::from_str(&row.get::<String, _>(0))?;
            let platforms: Vec<String> = serde_json::from_str(&row.get::<String, _>(1))?;
            if profiles.iter().any(|p| p == profile_name)
                && (platforms.is_empty() || platforms.iter().any(|p| p == platform))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
