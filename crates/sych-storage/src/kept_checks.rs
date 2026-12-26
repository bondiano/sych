//! Backend-neutral persistence, deduplication, isolation, and retirement for kept regression
//! checks (`#362`) on both `SQLite` and `PostgreSQL`.

use serde_json::json;
use sqlx::Row;
use sqlx::any::AnyRow;
use sych_core::kept_checks::{KeptCheck, KeptCheckState, KeptScenario};
use sych_core::publication::SummaryItemRef;
use sych_core::{FindingId, KeptCheckId, ResultId, RunId, SchemaVersion, Sha256Digest, Timestamp};

use crate::audit::Audit;
use crate::publish::{PublishClaim, claim_row};
use crate::{Storage, StorageError, Visibility};

/// Delivered summary operation together with freshness metadata and its immutable displayed
/// numbering (`summary_items`) so `/sych keep N` refuses stale or ambiguous references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveredSummary {
    pub claim: PublishClaim,
    pub relevance: String,
    pub observed_generation: Option<i64>,
    pub desired_generation: i64,
    pub finished_at: Option<i64>,
    pub summary_items: Option<Vec<SummaryItemRef>>,
}

/// Whether [`Storage::save_kept_check`] created a new active check or returned an existing
/// equivalent active check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveKeptCheckOutcome {
    Created,
    Deduplicated,
}

/// Result of [`Storage::retire_kept_check`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetireKeptCheckOutcome {
    pub check_id: KeptCheckId,
    pub state: KeptCheckState,
    pub already_retired: bool,
}

const SELECT_COLS: &str = "check_id, repository_id, access_scope, dedup_key, state, title,
    profile_name, profile_image_digest, scenario_json, scope_paths_json, source_change_id,
    source_change_number, source_head_oid, source_base_oid, source_run_id, source_result_id,
    source_finding_id, source_fingerprint, created_by, created_at, retired_by, retired_reason,
    retired_at";

fn decode_row(r: &AnyRow) -> Result<KeptCheck, StorageError> {
    let parse_uuid = |col: usize, label: &str| -> Result<uuid::Uuid, StorageError> {
        let raw: String = r.get(col);
        raw.parse()
            .map_err(|_| StorageError::Corrupt(format!("kept_checks.{label} `{raw}`")))
    };
    let parse_sha = |col: usize, label: &str| -> Result<Sha256Digest, StorageError> {
        let raw: String = r.get(col);
        raw.parse()
            .map_err(|_| StorageError::Corrupt(format!("kept_checks.{label} `{raw}`")))
    };
    let state_raw: String = r.get(4);
    let state = KeptCheckState::parse_stored(&state_raw)
        .ok_or_else(|| StorageError::Corrupt(format!("kept_checks.state `{state_raw}`")))?;
    let scenario_raw: String = r.get(8);
    let scenario: KeptScenario = serde_json::from_str(&scenario_raw)
        .map_err(|e| StorageError::Corrupt(format!("kept_checks.scenario_json: {e}")))?;
    let scope_raw: String = r.get(9);
    let scope_paths: Vec<String> = serde_json::from_str(&scope_raw)
        .map_err(|e| StorageError::Corrupt(format!("kept_checks.scope_paths_json: {e}")))?;
    let created_sec: i64 = r.get(19);
    let created_at = Timestamp::from_second(created_sec)
        .map_err(|e| StorageError::Corrupt(format!("kept_checks.created_at: {e}")))?;
    let retired_at = r
        .get::<Option<i64>, _>(22)
        .map(|s| {
            Timestamp::from_second(s)
                .map_err(|e| StorageError::Corrupt(format!("kept_checks.retired_at: {e}")))
        })
        .transpose()?;
    let source_change_number = r
        .get::<Option<i64>, _>(11)
        .and_then(|n| u64::try_from(n).ok());

    Ok(KeptCheck {
        schema_version: SchemaVersion,
        check_id: KeptCheckId(parse_uuid(0, "check_id")?),
        repository_id: r.get(1),
        access_scope: r.get(2),
        dedup_key: parse_sha(3, "dedup_key")?,
        state,
        title: r.get(5),
        profile_name: r.get(6),
        profile_image_digest: r.get(7),
        scenario,
        scope_paths,
        source_change_id: r.get(10),
        source_change_number,
        source_head_oid: r.get(12),
        source_base_oid: r.get(13),
        source_run_id: RunId(parse_uuid(14, "source_run_id")?),
        source_result_id: ResultId(parse_uuid(15, "source_result_id")?),
        source_finding_id: FindingId(parse_uuid(16, "source_finding_id")?),
        source_fingerprint: parse_sha(17, "source_fingerprint")?,
        created_by: r.get(18),
        created_at,
        retired_by: r.get(20),
        retired_reason: r.get(21),
        retired_at,
    })
}

impl Storage {
    /// Persists `check` in `(tenant_id, repository_id, access_scope)`. An equivalent active check
    /// (`dedup_key` + `state = 'ACTIVE'`) is deduplicated and returned without creating a
    /// duplicate row. Writes `KEPT_CHECK_CREATED` to `audit_events` in the same transaction when
    /// newly inserted.
    pub async fn save_kept_check(
        &self,
        tenant_id: &str,
        check: &KeptCheck,
    ) -> Result<(KeptCheck, SaveKeptCheckOutcome), StorageError> {
        let scenario_json = serde_json::to_string(&check.scenario)?;
        let scope_paths_json = serde_json::to_string(&check.scope_paths)?;
        let change_num = check
            .source_change_number
            .and_then(|n| i64::try_from(n).ok());
        let at = check.created_at.as_second();
        let mut tx = self.write().await?;
        let inserted: Option<i64> = sqlx::query_scalar(
            "INSERT INTO kept_checks (
                 check_id, tenant_id, repository_id, access_scope, dedup_key, state, title,
                 profile_name, profile_image_digest, scenario_json, scope_paths_json,
                 source_change_id, source_change_number, source_head_oid, source_base_oid,
                 source_run_id, source_result_id, source_finding_id, source_fingerprint,
                 created_by, created_at
             ) VALUES (
                 $1, $2, $3, $4, $5, 'ACTIVE', $6,
                 $7, $8, $9, $10,
                 $11, $12, $13, $14,
                 $15, $16, $17, $18,
                 $19, $20
             )
             ON CONFLICT (tenant_id, repository_id, dedup_key) WHERE state = 'ACTIVE'
             DO NOTHING
             RETURNING id",
        )
        .bind(check.check_id.to_string())
        .bind(tenant_id)
        .bind(check.repository_id)
        .bind(&check.access_scope)
        .bind(check.dedup_key.to_string())
        .bind(&check.title)
        .bind(&check.profile_name)
        .bind(&check.profile_image_digest)
        .bind(&scenario_json)
        .bind(&scope_paths_json)
        .bind(check.source_change_id)
        .bind(change_num)
        .bind(&check.source_head_oid)
        .bind(&check.source_base_oid)
        .bind(check.source_run_id.to_string())
        .bind(check.source_result_id.to_string())
        .bind(check.source_finding_id.to_string())
        .bind(check.source_fingerprint.to_string())
        .bind(&check.created_by)
        .bind(at)
        .fetch_optional(&mut *tx)
        .await?;

        if inserted.is_some() {
            Audit {
                tenant_id,
                actor: &check.created_by,
                action: "KEPT_CHECK_CREATED",
                target: check.check_id.to_string(),
                repository_id: Some(check.repository_id),
                metadata: json!({
                    "profile": check.profile_name,
                    "source_run_id": check.source_run_id,
                    "source_finding_id": check.source_finding_id,
                    "source_change_number": check.source_change_number,
                    "scope_paths": check.scope_paths,
                }),
                at,
            }
            .record(&mut tx)
            .await?;
            tx.commit().await?;
            return Ok((check.clone(), SaveKeptCheckOutcome::Created));
        }

        let existing = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {SELECT_COLS} FROM kept_checks
             WHERE tenant_id = $1 AND repository_id = $2 AND dedup_key = $3 AND state = 'ACTIVE'
             LIMIT 1"
        )))
        .bind(tenant_id)
        .bind(check.repository_id)
        .bind(check.dedup_key.to_string())
        .fetch_one(&mut *tx)
        .await?;
        let saved = decode_row(&existing)?;
        tx.commit().await?;
        Ok((saved, SaveKeptCheckOutcome::Deduplicated))
    }

    /// Lists kept checks of `repository_id` visible to `v`, newest first. Strictly enforces
    /// tenant and repository visibility boundaries.
    pub async fn list_kept_checks(
        &self,
        v: Visibility<'_>,
        repository_id: i64,
        state: Option<KeptCheckState>,
    ) -> Result<Vec<KeptCheck>, StorageError> {
        let state_str = state.map(KeptCheckState::as_str);
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {SELECT_COLS} FROM kept_checks
             WHERE tenant_id = $1 AND repository_id = $2 AND {}
               AND (CAST($4 AS TEXT) IS NULL OR state = $4)
             ORDER BY id DESC",
            visible!("repository_id", "$3")
        )))
        .bind(v.tenant_id)
        .bind(repository_id)
        .bind(v.set())
        .bind(state_str)
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(decode_row).collect()
    }

    /// Loads one kept check by `check_id` only if visible to `v`.
    pub async fn get_kept_check(
        &self,
        v: Visibility<'_>,
        check_id: KeptCheckId,
    ) -> Result<Option<KeptCheck>, StorageError> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {SELECT_COLS} FROM kept_checks
             WHERE tenant_id = $1 AND check_id = $2 AND {}",
            visible!("repository_id", "$3")
        )))
        .bind(v.tenant_id)
        .bind(check_id.to_string())
        .bind(v.set())
        .fetch_optional(self.pool())
        .await?;
        row.as_ref().map(decode_row).transpose()
    }

    /// Active kept checks strictly within `(tenant_id, repository_id, access_scope)` for replay
    /// during review execution, oldest first for deterministic ordering under per-review caps.
    pub async fn active_kept_checks_for_repo(
        &self,
        tenant_id: &str,
        repository_id: i64,
        access_scope: &str,
    ) -> Result<Vec<KeptCheck>, StorageError> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {SELECT_COLS} FROM kept_checks
             WHERE tenant_id = $1 AND repository_id = $2 AND access_scope = $3 AND state = 'ACTIVE'
             ORDER BY id ASC"
        )))
        .bind(tenant_id)
        .bind(repository_id)
        .bind(access_scope)
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(decode_row).collect()
    }

    /// Idempotently retires `check_id` if visible to `v`, recording `KEPT_CHECK_RETIRED` in
    /// `audit_events` in the same transaction on the first retirement. Returns `None` when
    /// absent or outside `v` (enforcing 404 isolation across tenants and repositories).
    pub async fn retire_kept_check(
        &self,
        v: Visibility<'_>,
        check_id: KeptCheckId,
        actor: &str,
        reason: &str,
        at: Timestamp,
    ) -> Result<Option<RetireKeptCheckOutcome>, StorageError> {
        let mut tx = self.write().await?;
        let found = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT id, repository_id, state FROM kept_checks
             WHERE tenant_id = $1 AND check_id = $2 AND {}",
            visible!("repository_id", "$3")
        )))
        .bind(v.tenant_id)
        .bind(check_id.to_string())
        .bind(v.set())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = found else {
            tx.commit().await?;
            return Ok(None);
        };
        let row_id: i64 = row.get(0);
        let repository_id: i64 = row.get(1);
        let state_raw: String = row.get(2);
        if state_raw == "RETIRED" {
            tx.commit().await?;
            return Ok(Some(RetireKeptCheckOutcome {
                check_id,
                state: KeptCheckState::Retired,
                already_retired: true,
            }));
        }

        let sec = at.as_second();
        sqlx::query(
            "UPDATE kept_checks
             SET state = 'RETIRED', retired_by = $1, retired_reason = $2, retired_at = $3
             WHERE id = $4",
        )
        .bind(actor)
        .bind(reason)
        .bind(sec)
        .bind(row_id)
        .execute(&mut *tx)
        .await?;
        Audit {
            tenant_id: v.tenant_id,
            actor,
            action: "KEPT_CHECK_RETIRED",
            target: check_id.to_string(),
            repository_id: Some(repository_id),
            metadata: json!({ "reason": reason }),
            at: sec,
        }
        .record(&mut tx)
        .await?;
        tx.commit().await?;
        Ok(Some(RetireKeptCheckOutcome {
            check_id,
            state: KeptCheckState::Retired,
            already_retired: false,
        }))
    }

    /// Locates the immutable run id that produced `finding_id` on `change_id` (even if a later
    /// fix resolved the finding and removed it from the latest summary).
    pub async fn find_finding_run(
        &self,
        change_id: i64,
        finding_id: &str,
    ) -> Result<Option<RunId>, StorageError> {
        let run_raw: Option<String> = sqlx::query_scalar(
            "SELECT last_run_id FROM findings
             WHERE change_id = $1 AND finding_id = $2
             ORDER BY id DESC LIMIT 1",
        )
        .bind(change_id)
        .bind(finding_id)
        .fetch_optional(self.pool())
        .await?;
        if let Some(raw) = run_raw {
            let id = raw
                .parse()
                .map_err(|_| StorageError::Corrupt(format!("findings.last_run_id `{raw}`")))?;
            return Ok(Some(RunId(id)));
        }

        Ok(None)
    }

    /// Completed review run IDs of `change_id`, newest first (fallback lookup for stable finding
    /// IDs before lineage runs or across historical revisions).
    pub async fn completed_runs_of_change(
        &self,
        change_id: i64,
    ) -> Result<Vec<RunId>, StorageError> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM runs
             WHERE change_id = $1 AND state = 'COMPLETED' AND mode = 'REVIEW'
             ORDER BY generation DESC, created_at DESC",
        )
        .bind(change_id)
        .fetch_all(self.pool())
        .await?;
        rows.into_iter()
            .map(|raw| {
                raw.parse()
                    .map(RunId)
                    .map_err(|_| StorageError::Corrupt(format!("runs.id `{raw}`")))
            })
            .collect()
    }

    /// Latest delivered summary with relevance, generation, delivery time, and persisted
    /// `summary_items` numbering.
    pub async fn delivered_summary_state(
        &self,
        change_id: i64,
    ) -> Result<Option<DeliveredSummary>, StorageError> {
        let r = sqlx::query(
            "SELECT o.id, o.object_id, p.change_id, c.tenant_id, c.access_scope, p.slot, p.marker,
                 p.remote_id, o.run_id, o.result_id, o.generation, o.attempts,
                 coalesce(o.owner, ''), o.lease_epoch, p.kind, p.fingerprint, p.anchor,
                 coalesce((SELECT r.block_on FROM runs r WHERE r.id = o.run_id),
                     (SELECT r.block_on FROM runs r WHERE r.change_id = p.change_id
                         AND r.block_on IS NOT NULL ORDER BY r.generation DESC LIMIT 1)),
                 p.relevance, p.observed_generation, c.desired_generation, o.finished_at,
                 o.summary_items
             FROM publication_operations o JOIN publication_objects p ON p.id = o.object_id
             JOIN changes c ON c.id = p.change_id
             WHERE p.change_id = $1 AND p.slot = 'summary' AND o.state = 'DELIVERED'
             ORDER BY o.id DESC LIMIT 1",
        )
        .bind(change_id)
        .fetch_optional(self.pool())
        .await?;
        let Some(r) = r else {
            return Ok(None);
        };
        let claim = claim_row(&r)?;
        let summary_items = r
            .get::<Option<String>, _>(22)
            .map(|raw| {
                serde_json::from_str::<Vec<SummaryItemRef>>(&raw).map_err(|e| {
                    StorageError::Corrupt(format!("publication_operations.summary_items: {e}"))
                })
            })
            .transpose()?;
        Ok(Some(DeliveredSummary {
            claim,
            relevance: r.get(18),
            observed_generation: r.get(19),
            desired_generation: r.get(20),
            finished_at: r.get(21),
            summary_items,
        }))
    }

    /// Persists the exact 1-based numbering shown in a summary publication operation.
    pub async fn record_summary_items(
        &self,
        op_id: i64,
        items: &[SummaryItemRef],
    ) -> Result<(), StorageError> {
        let encoded = serde_json::to_string(items)?;
        let mut tx = self.write().await?;
        sqlx::query("UPDATE publication_operations SET summary_items = $1 WHERE id = $2")
            .bind(encoded)
            .bind(op_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
