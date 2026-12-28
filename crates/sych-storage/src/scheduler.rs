//! Change state, generations and the event log. A generation, the supersede
//! of the active one and its job commit in one transaction.

use sqlx::Row;
use sych_core::schedule::{Latest, RunInputs, ScmState, Trigger};
use sych_core::{RunId, Timestamp, canonical_json, sha256};

use crate::audit::Audit;
use crate::runtime_dispatch::cancel_assignments_for_run;
use crate::{Partition, RunHandle, Storage, StorageError};

/// A change with its repository binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRow {
    pub id: i64,
    pub repository_id: i64,
    pub partition: Partition,
    pub change_key: String,
    pub connection_id: String,
    pub repository_external_id: String,
    pub full_name: String,
    pub installation_id: Option<u64>,
    pub number: u64,
    pub scm_state: Option<String>,
    pub head_sha: Option<String>,
    pub base_ref: Option<String>,
    pub merge_commit_sha: Option<String>,
    pub merged_at: Option<i64>,
}

fn json(value: &impl serde::Serialize) -> Result<String, StorageError> {
    Ok(String::from_utf8_lossy(&canonical_json(value)?).into_owned())
}

fn unsigned(value: i64) -> u64 {
    u64::try_from(value).unwrap_or_default()
}

impl Storage {
    pub async fn change(&self, change_id: i64) -> Result<ChangeRow, StorageError> {
        let r = sqlx::query(
            "SELECT c.id, c.tenant_id, c.access_scope, c.change_key, r.connection_id,
                 r.full_name, r.installation_id, c.external_number, c.scm_state, c.head_sha,
                 r.external_id, r.id, c.base_ref, c.merge_commit_sha, c.merged_at
             FROM changes c JOIN repositories r ON r.id = c.repository_id WHERE c.id = $1",
        )
        .bind(change_id)
        .fetch_optional(self.pool())
        .await?
        .ok_or_else(|| StorageError::Conflict(format!("change {change_id} has no binding")))?;
        Ok(ChangeRow {
            id: r.get(0),
            repository_id: r.get(11),
            partition: Partition {
                tenant_id: r.get(1),
                access_scope: r.get(2),
            },
            change_key: r.get(3),
            connection_id: r.get(4),
            repository_external_id: r.get(10),
            full_name: r.get(5),
            installation_id: r.get::<Option<i64>, _>(6).map(unsigned),
            number: unsigned(r.get::<Option<i64>, _>(7).unwrap_or_default()),
            scm_state: r.get(8),
            head_sha: r.get(9),
            base_ref: r.get(12),
            merge_commit_sha: r.get(13),
            merged_at: r.get(14),
        })
    }

    /// Changes of a connection the scheduler believes open, for reconciliation.
    pub async fn open_changes(&self, connection_id: &str) -> Result<Vec<ChangeRow>, StorageError> {
        let ids: Vec<i64> = sqlx::query(
            "SELECT c.id FROM changes c JOIN repositories r ON r.id = c.repository_id
             WHERE r.connection_id = $1 AND coalesce(c.scm_state, 'OPEN') IN ('OPEN', 'DRAFT')",
        )
        .bind(connection_id)
        .fetch_all(self.pool())
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
        let mut out = Vec::new();
        for id in ids {
            out.push(self.change(id).await?);
        }
        Ok(out)
    }

    /// The API state of the change, recorded before any decision.
    pub async fn sync_change(
        &self,
        change_id: i64,
        state: &ScmState,
        now: Timestamp,
    ) -> Result<(), StorageError> {
        let scm = match (state.open, state.merged, state.draft) {
            (false, true, _) => "MERGED",
            (false, false, _) => "CLOSED",
            (true, _, true) => "DRAFT",
            (true, _, false) => "OPEN",
        };
        let mut tx = self.write().await?;
        sqlx::query(
            "UPDATE changes SET scm_state = $1, head_sha = $2, base_sha = $3, base_ref = $4,
                 fork = $5, synced_at = $6, merge_commit_sha = $7, merged_at = $8 WHERE id = $9",
        )
        .bind(scm)
        .bind(&state.head_sha)
        .bind(&state.base_sha)
        .bind(&state.base_ref)
        .bind(i64::from(state.fork))
        .bind(now.as_second())
        .bind(&state.merge_commit_sha)
        .bind(state.merged_at)
        .bind(change_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The newest generation of a change, as the decision needs it.
    pub async fn latest(&self, change_id: i64) -> Result<Option<Latest>, StorageError> {
        let row = sqlx::query(
            "SELECT id, inputs, state, stage, expected_sources FROM runs
             WHERE change_id = $1 AND inputs IS NOT NULL AND mode = 'REVIEW'
             ORDER BY generation DESC LIMIT 1",
        )
        .bind(change_id)
        .fetch_optional(self.pool())
        .await?;
        let Some(r) = row else { return Ok(None) };
        let inputs: String = r.get(1);
        let state: String = r.get(2);
        let expected: Option<String> = r.get(4);
        let missing = expected
            .and_then(|e| serde_json::from_str::<serde_json::Value>(&e).ok())
            .is_some_and(|e| e["missing"].as_array().is_some_and(|m| !m.is_empty()));
        Ok(Some(Latest {
            run_id: r.get(0),
            inputs: serde_json::from_str::<RunInputs>(&inputs)?,
            active: ["QUEUED", "WAITING_EVIDENCE", "RUNNING"].contains(&state.as_str()),
            // Inputs freeze when analysis starts; PREPARE and EVIDENCE may still take CI.
            frozen: !["PREPARE", "EVIDENCE"].contains(&r.get::<String, _>(3).as_str()),
            missing_sources: missing,
        }))
    }

    pub async fn log_event(
        &self,
        change_id: i64,
        run_id: Option<&str>,
        kind: &str,
        detail: &str,
        now: Timestamp,
    ) -> Result<(), StorageError> {
        let mut tx = self.write().await?;
        sqlx::query(
            "INSERT INTO change_events (change_id, run_id, kind, detail, at) VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(change_id)
        .bind(run_id)
        .bind(kind)
        .bind(detail)
        .bind(now.as_second())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// `(kind, detail, run)` of every logged event of a change, oldest first.
    pub async fn change_events(
        &self,
        change_id: i64,
    ) -> Result<Vec<(String, String, Option<String>)>, StorageError> {
        let rows = sqlx::query(
            "SELECT kind, detail, run_id FROM change_events WHERE change_id = $1 ORDER BY id",
        )
        .bind(change_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect())
    }

    pub async fn consume_intent(&self, intent_id: i64, now: Timestamp) -> Result<(), StorageError> {
        let mut tx = self.write().await?;
        sqlx::query(
            "UPDATE change_intents SET consumed_at = $1 WHERE id = $2 AND consumed_at IS NULL",
        )
        .bind(now.as_second())
        .bind(intent_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The next generation and its analysis job; an active older run is superseded and its
    /// job cancelled, which revokes its lease. A playground run (`inputs.playground`) takes the
    /// current generation instead, supersedes nothing and is born with its lineage applied, so
    /// no finding comes of it.
    pub async fn generate(
        &self,
        change_id: i64,
        inputs: &RunInputs,
        deadline: i64,
        max_attempts: u32,
        now: Timestamp,
    ) -> Result<RunHandle, StorageError> {
        let at = now.as_second();
        let playground = inputs.playground;
        let mut tx = self.write().await?;
        let superseded = if playground {
            Vec::new()
        } else {
            supersede(&mut tx, change_id, at).await?
        };
        let change = sqlx::query(if playground {
            "SELECT tenant_id, access_scope, desired_generation, repository_id FROM changes
             WHERE id = $1"
        } else {
            "UPDATE changes SET desired_generation = desired_generation + 1 WHERE id = $1
             RETURNING tenant_id, access_scope, desired_generation, repository_id"
        })
        .bind(change_id)
        .fetch_one(&mut *tx)
        .await?;
        let partition = Partition {
            tenant_id: change.get(0),
            access_scope: change.get(1),
        };
        let generation: i64 = change.get(2);
        let id = RunId::new_v7();
        let text = json(inputs)?;
        let parent = match &inputs.trigger {
            Trigger::Successor { parent, .. } => Some(parent.clone()),
            _ => None,
        };
        sqlx::query(
            "INSERT INTO runs (id, tenant_id, access_scope, change_id, generation, parent_run_id,
                 inputs, inputs_digest, state, stage, created_at, mode, lineage_applied)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'QUEUED', 'PREPARE', $9, $10, $11)",
        )
        .bind(id.to_string())
        .bind(&partition.tenant_id)
        .bind(&partition.access_scope)
        .bind(change_id)
        .bind(generation)
        .bind(parent)
        .bind(&text)
        .bind(sha256(text.as_bytes()).to_string())
        .bind(at)
        .bind(if playground { "PLAYGROUND" } else { "REVIEW" })
        .bind(i64::from(playground))
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO jobs (run_id, kind, task_key, state, deadline, max_attempts,
                 next_attempt_at, created_at)
             VALUES ($1, 'ANALYSIS', '', 'QUEUED', $2, $3, $4, $5)",
        )
        .bind(id.to_string())
        .bind(deadline)
        .bind(i64::from(max_attempts))
        .bind(at)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        for run in &superseded {
            log(&mut tx, change_id, run, "SUPERSEDED", &id.to_string(), at).await?;
        }
        // The change's event log tells its reviews; a playground run is in the audit only.
        if !playground {
            log(&mut tx, change_id, &id.to_string(), "GENERATED", &text, at).await?;
        }

        if let Some(audit) = requested(&partition.tenant_id, id, change.get(3), inputs, at) {
            audit.record(&mut tx).await?;
        }

        tx.commit().await?;
        Ok(RunHandle {
            id,
            partition,
            generation: unsigned(generation),
            fence: None,
        })
    }

    /// Cancels the active runs and their jobs; a committed result keeps its state.
    pub async fn cancel_change(
        &self,
        change_id: i64,
        reason: &str,
        now: Timestamp,
    ) -> Result<Vec<String>, StorageError> {
        let at = now.as_second();
        let mut tx = self.write().await?;
        let cancelled: Vec<String> = sqlx::query(concat!(
            "UPDATE runs SET state = 'CANCELLED', failure = $1, finished_at = $2
             WHERE change_id = $3 AND state IN ",
            active!(),
            " RETURNING id"
        ))
        .bind(reason)
        .bind(at)
        .bind(change_id)
        .fetch_all(&mut *tx)
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
        for run in &cancelled {
            sqlx::query(
                "UPDATE jobs SET state = 'CANCELLED', lease_epoch = lease_epoch + 1,
                     finished_at = $1 WHERE run_id = $2 AND state IN ('QUEUED', 'CLAIMED')",
            )
            .bind(at)
            .bind(run)
            .execute(&mut *tx)
            .await?;
            cancel_assignments_for_run(&mut tx, run, reason, at).await?;
            log(&mut tx, change_id, run, "CANCELLED", reason, at).await?;
        }
        // Unsent publication stops too; an uncertain one stays for read-only reconciliation.
        sqlx::query(
            "UPDATE publication_operations SET state = 'CANCELLED', last_error = $1, finished_at = $2
             WHERE state = 'PENDING' AND object_id IN
                 (SELECT id FROM publication_objects WHERE change_id = $3)",
        )
        .bind(reason)
        .bind(at)
        .bind(change_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(cancelled)
    }

    /// Makes a run waiting for evidence claimable now.
    pub async fn wake(&self, run_id: &str, now: Timestamp) -> Result<bool, StorageError> {
        let mut tx = self.write().await?;
        let done = sqlx::query(
            "UPDATE jobs SET next_attempt_at = $1 WHERE run_id = $2 AND state = 'QUEUED'",
        )
        .bind(now.as_second())
        .bind(run_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() > 0)
    }

    /// `(state, stage, generation, parent)` of a run in a tenant.
    pub async fn run_row(
        &self,
        tenant_id: &str,
        run: &str,
    ) -> Result<(String, String, i64, Option<String>), StorageError> {
        let r = sqlx::query(
            "SELECT state, stage, generation, parent_run_id FROM runs WHERE id = $1 AND tenant_id = $2",
        )
        .bind(run)
        .bind(tenant_id)
        .fetch_optional(self.pool())
        .await?
        .ok_or_else(|| StorageError::Conflict(format!("run {run} not found")))?;
        Ok((r.get(0), r.get(1), r.get(2), r.get(3)))
    }
}

async fn log(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    change_id: i64,
    run: &str,
    kind: &str,
    detail: &str,
    at: i64,
) -> Result<(), StorageError> {
    sqlx::query(
        "INSERT INTO change_events (change_id, run_id, kind, detail, at) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(change_id)
    .bind(run)
    .bind(kind)
    .bind(detail)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Supersedes the change's active reviews and cancels their jobs, which revokes their leases.
async fn supersede(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    change_id: i64,
    at: i64,
) -> Result<Vec<String>, StorageError> {
    let superseded: Vec<String> = sqlx::query(concat!(
        "UPDATE runs SET state = 'SUPERSEDED', finished_at = $1
         WHERE change_id = $2 AND mode = 'REVIEW' AND state IN ",
        active!(),
        " RETURNING id"
    ))
    .bind(at)
    .bind(change_id)
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(|r| r.get(0))
    .collect();
    for run in &superseded {
        sqlx::query(
            "UPDATE jobs SET state = 'CANCELLED', lease_epoch = lease_epoch + 1,
                 finished_at = $1 WHERE run_id = $2 AND state IN ('QUEUED', 'CLAIMED')",
        )
        .bind(at)
        .bind(run)
        .execute(&mut **tx)
        .await?;
        cancel_assignments_for_run(tx, run, "superseded by newer generation", at).await?;
    }
    Ok(superseded)
}

/// The audit row of a run a person or client asked for: through the API, the CLI or a PR
/// command. Runs the change itself triggered are not audited.
fn requested<'a>(
    tenant_id: &'a str,
    run: RunId,
    repository_id: Option<i64>,
    inputs: &'a RunInputs,
    at: i64,
) -> Option<Audit<'a>> {
    let Trigger::Manual { actor, deep } = &inputs.trigger else {
        return None;
    };
    Some(Audit {
        tenant_id,
        actor,
        action: if inputs.playground {
            "PLAYGROUND_REQUESTED"
        } else {
            "RUN_REQUESTED"
        },
        target: format!("run:{run}"),
        repository_id,
        metadata: serde_json::json!({"deep": deep, "publish": inputs.publish}),
        at,
    })
}
