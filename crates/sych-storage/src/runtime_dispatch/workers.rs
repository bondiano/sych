//! Worker registration, token-hash authentication, heartbeats, draining, and revocation.

use sqlx::Row;
use sqlx::any::AnyRow;
use sych_core::runtime_dispatch::{WorkerRegistration, WorkerStatus};
use sych_core::{Timestamp, WorkerId};

use crate::audit::Audit;
use crate::{Storage, StorageError};

use super::{NewWorker, RevokeWorkerOutcome, parse_worker_id};

pub(super) fn decode_worker(row: &AnyRow) -> Result<WorkerRegistration, StorageError> {
    let id_raw: String = row.get(0);
    let profiles_json: String = row.get(3);
    let platforms_json: String = row.get(4);
    let state_raw: String = row.get(6);
    let status = WorkerStatus::parse_stored(&state_raw)
        .ok_or_else(|| StorageError::Corrupt(format!("worker state `{state_raw}`")))?;
    let capacity = u32::try_from(row.get::<i64, _>(5)).unwrap_or(0);
    Ok(WorkerRegistration {
        worker_id: parse_worker_id(&id_raw)?,
        tenant_id: row.get(1),
        name: row.get(2),
        profiles: serde_json::from_str(&profiles_json)?,
        platforms: serde_json::from_str(&platforms_json)?,
        capacity,
        status,
        last_heartbeat_at: row.get(7),
        created_by: row.get(8),
        created_at: row.get(9),
        revoked_at: row.get(10),
        revoked_by: row.get(11),
        revoked_reason: row.get(12),
    })
}

macro_rules! worker_select {
    ($where:literal) => {
        concat!(
            "SELECT id, tenant_id, name, profiles_json, platforms_json, capacity,
                state, last_heartbeat_at, created_by, created_at, revoked_at, revoked_by,
                revoked_reason
             FROM execution_workers ",
            $where
        )
    };
}

impl Storage {
    /// Registers a new isolated execution worker, storing only `token_sha256` and recording an
    /// audit event in the same transaction.
    pub async fn register_worker(
        &self,
        new: &NewWorker<'_>,
        now: Timestamp,
    ) -> Result<WorkerRegistration, StorageError> {
        let worker_id = WorkerId::new_v7();
        let at = now.as_second();
        let profiles_json = serde_json::to_string(new.profiles)?;
        let platforms_json = serde_json::to_string(new.platforms)?;
        let mut tx = self.write().await?;
        sqlx::query(
            "INSERT INTO execution_workers (
                 id, tenant_id, name, token_sha256, profiles_json, platforms_json,
                 capacity, state, last_heartbeat_at, created_by, created_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, 'ACTIVE', $8, $9, $10)",
        )
        .bind(worker_id.to_string())
        .bind(new.tenant_id)
        .bind(new.name)
        .bind(new.token_sha256)
        .bind(&profiles_json)
        .bind(&platforms_json)
        .bind(i64::from(new.capacity))
        .bind(at)
        .bind(new.created_by)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        Audit {
            tenant_id: new.tenant_id,
            actor: new.created_by,
            action: "WORKER_REGISTERED",
            target: format!("worker:{worker_id}"),
            repository_id: None,
            metadata: serde_json::json!({
                "name": new.name,
                "profiles": new.profiles,
                "platforms": new.platforms,
                "capacity": new.capacity,
            }),
            at,
        }
        .record(&mut tx)
        .await?;
        tx.commit().await?;
        Ok(WorkerRegistration {
            worker_id,
            tenant_id: new.tenant_id.to_owned(),
            name: new.name.to_owned(),
            profiles: new.profiles.to_vec(),
            platforms: new.platforms.to_vec(),
            capacity: new.capacity,
            status: WorkerStatus::Active,
            last_heartbeat_at: at,
            created_by: new.created_by.to_owned(),
            created_at: at,
            revoked_at: None,
            revoked_by: None,
            revoked_reason: None,
        })
    }

    /// Resolves a worker by the SHA-256 hash of its bearer token; returns `None` if unknown.
    pub async fn worker_by_token_sha256(
        &self,
        token_sha256: &str,
    ) -> Result<Option<WorkerRegistration>, StorageError> {
        let row = sqlx::query(worker_select!("WHERE token_sha256 = $1"))
            .bind(token_sha256)
            .fetch_optional(self.pool())
            .await?;
        row.as_ref().map(decode_worker).transpose()
    }

    /// Reads one worker strictly within `tenant_id`.
    pub async fn get_worker(
        &self,
        tenant_id: &str,
        worker_id: WorkerId,
    ) -> Result<Option<WorkerRegistration>, StorageError> {
        let row = sqlx::query(worker_select!("WHERE id = $1 AND tenant_id = $2"))
            .bind(worker_id.to_string())
            .bind(tenant_id)
            .fetch_optional(self.pool())
            .await?;
        row.as_ref().map(decode_worker).transpose()
    }

    /// Lists all registered workers of `tenant_id`, newest first.
    pub async fn list_workers(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<WorkerRegistration>, StorageError> {
        let rows = sqlx::query(worker_select!(
            "WHERE tenant_id = $1 ORDER BY created_at DESC, id DESC"
        ))
        .bind(tenant_id)
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(decode_worker).collect()
    }

    /// Refreshes a worker's heartbeat timestamp and optional advertised capabilities.
    /// Revoked workers are rejected (`Ok(None)`).
    pub async fn heartbeat_worker(
        &self,
        tenant_id: &str,
        worker_id: WorkerId,
        capacity: Option<u32>,
        profiles: Option<&[String]>,
        platforms: Option<&[String]>,
        now: Timestamp,
    ) -> Result<Option<WorkerRegistration>, StorageError> {
        let at = now.as_second();
        let profiles_json = profiles.map(serde_json::to_string).transpose()?;
        let platforms_json = platforms.map(serde_json::to_string).transpose()?;
        let mut tx = self.write().await?;
        let updated = sqlx::query(
            "UPDATE execution_workers
             SET last_heartbeat_at = $1,
                 capacity = coalesce($2, capacity),
                 profiles_json = coalesce($3, profiles_json),
                 platforms_json = coalesce($4, platforms_json)
             WHERE id = $5 AND tenant_id = $6 AND state IN ('ACTIVE', 'DRAINING')",
        )
        .bind(at)
        .bind(capacity.map(i64::from))
        .bind(profiles_json)
        .bind(platforms_json)
        .bind(worker_id.to_string())
        .bind(tenant_id)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            tx.commit().await?;
            return Ok(None);
        }

        let row = sqlx::query(worker_select!("WHERE id = $1 AND tenant_id = $2"))
            .bind(worker_id.to_string())
            .bind(tenant_id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Some(decode_worker(&row)?))
    }

    /// Transitions an `ACTIVE` worker to `DRAINING` so it finishes in-flight assignments without
    /// claiming new ones. Returns `None` when not found in `tenant_id`.
    pub async fn drain_worker(
        &self,
        tenant_id: &str,
        worker_id: WorkerId,
        actor: &str,
        reason: Option<&str>,
        now: Timestamp,
    ) -> Result<Option<WorkerRegistration>, StorageError> {
        let at = now.as_second();
        let mut tx = self.write().await?;
        let updated = sqlx::query(
            "UPDATE execution_workers SET state = 'DRAINING'
             WHERE id = $1 AND tenant_id = $2 AND state = 'ACTIVE'",
        )
        .bind(worker_id.to_string())
        .bind(tenant_id)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() == 1 {
            Audit {
                tenant_id,
                actor,
                action: "WORKER_DRAINED",
                target: format!("worker:{worker_id}"),
                repository_id: None,
                metadata: serde_json::json!({ "reason": reason }),
                at,
            }
            .record(&mut tx)
            .await?;
        }

        let row = sqlx::query(worker_select!("WHERE id = $1 AND tenant_id = $2"))
            .bind(worker_id.to_string())
            .bind(tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        row.as_ref().map(decode_worker).transpose()
    }

    /// Immediately revokes a worker, bumps `lease_epoch` and requeues (or expires) any `CLAIMED`
    /// assignments held by it, and writes an audit record in the same transaction.
    pub async fn revoke_worker(
        &self,
        tenant_id: &str,
        worker_id: WorkerId,
        actor: &str,
        reason: &str,
        now: Timestamp,
    ) -> Result<Option<RevokeWorkerOutcome>, StorageError> {
        let at = now.as_second();
        let mut tx = self.write().await?;
        let existing = sqlx::query(worker_select!("WHERE id = $1 AND tenant_id = $2"))
            .bind(worker_id.to_string())
            .bind(tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
        if existing.is_none() {
            tx.commit().await?;
            return Ok(None);
        }

        sqlx::query(
            "UPDATE execution_workers
             SET state = 'REVOKED',
                 revoked_at = coalesce(revoked_at, $1),
                 revoked_by = coalesce(revoked_by, $2),
                 revoked_reason = coalesce(revoked_reason, $3)
             WHERE id = $4 AND tenant_id = $5",
        )
        .bind(at)
        .bind(actor)
        .bind(reason)
        .bind(worker_id.to_string())
        .bind(tenant_id)
        .execute(&mut *tx)
        .await?;

        // Reclaim in-flight assignments held by this worker immediately: bump lease_epoch so
        // any late submission from the revoked worker is fenced out.
        let expired = sqlx::query(
            "UPDATE check_assignments
             SET state = 'EXPIRED', worker_id = NULL, lease_epoch = lease_epoch + 1,
                 lease_until = NULL, error = 'worker revoked', finished_at = $1
             WHERE worker_id = $2 AND tenant_id = $3 AND state = 'CLAIMED'
               AND (attempts >= max_attempts OR deadline <= $4)",
        )
        .bind(at)
        .bind(worker_id.to_string())
        .bind(tenant_id)
        .bind(at)
        .execute(&mut *tx)
        .await?;

        let requeued = sqlx::query(
            "UPDATE check_assignments
             SET state = 'QUEUED', worker_id = NULL, lease_epoch = lease_epoch + 1,
                 lease_until = NULL, error = 'worker revoked'
             WHERE worker_id = $1 AND tenant_id = $2 AND state = 'CLAIMED'",
        )
        .bind(worker_id.to_string())
        .bind(tenant_id)
        .execute(&mut *tx)
        .await?;

        let reclaimed = expired.rows_affected() + requeued.rows_affected();
        Audit {
            tenant_id,
            actor,
            action: "WORKER_REVOKED",
            target: format!("worker:{worker_id}"),
            repository_id: None,
            metadata: serde_json::json!({
                "reason": reason,
                "reclaimed_assignments": reclaimed,
            }),
            at,
        }
        .record(&mut tx)
        .await?;

        let updated = sqlx::query(worker_select!("WHERE id = $1 AND tenant_id = $2"))
            .bind(worker_id.to_string())
            .bind(tenant_id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Some(RevokeWorkerOutcome {
            worker: decode_worker(&updated)?,
            reclaimed_assignments: reclaimed,
        }))
    }
}
