//! Outbox intents created by finalization: the publication a committed result asks
//! for lands in the same transaction as the result pointer, so a crash after commit leaves a
//! durable intent for the publisher and never a second analysis.

use sqlx::{Any, Row, Transaction};
use sych_core::{ResultId, schedule::RunInputs};

use crate::audit::Audit;
use crate::{RunHandle, StorageError};

/// The failure code of an inline comment GitHub refused at its position; the finding moves to
/// the summary.
pub const INVALID_ANCHOR: &str = "INVALID_ANCHOR";

fn publication_flags(inputs: Option<&str>) -> Result<(bool, bool), StorageError> {
    let inputs = inputs.map(serde_json::from_str::<RunInputs>).transpose()?;
    // A playground run publishes nothing, whatever its other flags say.
    Ok(inputs
        .filter(|inputs| !inputs.playground)
        .map_or((false, false), |inputs| (inputs.publish, inputs.checks)))
}

/// Queues the summary revision of `result` when the run's inputs ask for publication; an older
/// unsent revision of the same object is superseded. Returns the operation id.
pub(crate) async fn enqueue(
    tx: &mut Transaction<'_, Any>,
    run: &RunHandle,
    result: ResultId,
    at: i64,
) -> Result<Option<i64>, StorageError> {
    enqueue_summary(tx, &run.id.to_string(), &result.to_string(), at, false).await
}

/// The summary operation of a committed run; `force` publishes even when the run's inputs did
/// not ask for it (an authorized `sych publish`).
async fn enqueue_summary(
    tx: &mut Transaction<'_, Any>,
    run_id: &str,
    result: &str,
    at: i64,
    force: bool,
) -> Result<Option<i64>, StorageError> {
    let row = sqlx::query("SELECT change_id, generation, inputs, mode FROM runs WHERE id = $1")
        .bind(run_id)
        .fetch_one(&mut **tx)
        .await?;
    let (change_id, generation, inputs): (i64, i64, Option<String>) =
        (row.get(0), row.get(1), row.get(2));
    if row.get::<String, _>(3) == "PLAYGROUND" {
        return Ok(None);
    }

    let (publish, _) = publication_flags(inputs.as_deref())?;
    enqueue_check(tx, run_id, result, at).await?;
    if !publish && !force {
        return Ok(None);
    }

    let object: i64 = sqlx::query(
        "INSERT INTO publication_objects (change_id, slot, kind, marker, desired_generation,
             desired_result_id, updated_at)
         VALUES ($1, 'summary', 'SUMMARY', $2, $3, $4, $5)
         ON CONFLICT (change_id, slot) DO UPDATE SET
             desired_generation = excluded.desired_generation,
             desired_result_id = excluded.desired_result_id, updated_at = excluded.updated_at
         RETURNING id",
    )
    .bind(change_id)
    .bind(format!("sych:summary:{change_id}"))
    .bind(generation)
    .bind(result)
    .bind(at)
    .fetch_one(&mut **tx)
    .await?
    .get(0);
    sqlx::query(
        "UPDATE publication_operations SET state = 'SUPERSEDED', finished_at = $1
         WHERE object_id = $2 AND state = 'PENDING' AND generation <> $3",
    )
    .bind(at)
    .bind(object)
    .bind(generation)
    .execute(&mut **tx)
    .await?;
    let op: Option<i64> = sqlx::query(
        "INSERT INTO publication_operations (object_id, run_id, result_id, generation, state,
             next_action_at, created_at)
         VALUES ($1, $2, $3, $4, 'PENDING', $5, $6)
         ON CONFLICT (object_id, generation) DO NOTHING RETURNING id",
    )
    .bind(object)
    .bind(run_id)
    .bind(result)
    .bind(generation)
    .bind(at)
    .bind(at)
    .fetch_optional(&mut **tx)
    .await?
    .map(|r| r.get(0));
    Ok(op)
}

impl crate::Storage {
    /// Queues the summary of a committed run on an authorized request; a revision already
    /// queued or sent is left as it is.
    pub async fn enqueue_publication(
        &self,
        tenant_id: &str,
        run_id: &str,
        actor: &str,
        at: i64,
    ) -> Result<Option<i64>, StorageError> {
        let mut tx = self.write().await?;
        let row = sqlx::query(
            "SELECT u.result_id, c.repository_id, u.mode FROM runs u
             JOIN changes c ON c.id = u.change_id
             WHERE u.id = $1 AND u.tenant_id = $2 AND u.state = 'COMPLETED'",
        )
        .bind(run_id)
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StorageError::Conflict(format!("run {run_id} has no committed result")))?;
        if row.get::<String, _>(2) == "PLAYGROUND" {
            return Err(StorageError::Conflict(format!(
                "run {run_id} is a playground run, which is never published"
            )));
        }

        let result: String = row.get(0);
        let op = enqueue_summary(&mut tx, run_id, &result, at, true).await?;
        // The request is the action; `operation` is null when this revision was already queued.
        Audit {
            tenant_id,
            actor,
            action: "PUBLICATION_REQUESTED",
            target: format!("run:{run_id}"),
            repository_id: row.get(1),
            metadata: serde_json::json!({"operation": op}),
            at,
        }
        .record(&mut tx)
        .await?;

        tx.commit().await?;
        Ok(op)
    }
}

/// One queued or sent revision of a publication object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operation {
    pub id: i64,
    pub object_id: i64,
    pub slot: String,
    pub state: String,
    pub generation: i64,
    pub result_id: String,
}

impl crate::Storage {
    /// Every operation of a change's publication objects, oldest first.
    pub async fn operations(&self, change_id: i64) -> Result<Vec<Operation>, StorageError> {
        let rows = sqlx::query(
            "SELECT o.id, o.object_id, p.slot, o.state, o.generation, o.result_id
             FROM publication_operations o JOIN publication_objects p ON p.id = o.object_id
             WHERE p.change_id = $1 ORDER BY o.id",
        )
        .bind(change_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .iter()
            .map(|r| Operation {
                id: r.get(0),
                object_id: r.get(1),
                slot: r.get(2),
                state: r.get(3),
                generation: r.get(4),
                result_id: r.get(5),
            })
            .collect())
    }
}

impl crate::Storage {
    /// Queues inline comments planned for a revision: one object per fingerprint, created once;
    /// a fingerprint that already has an object is left alone. Returns the new operation ids.
    pub async fn enqueue_inline(
        &self,
        change_id: i64,
        run_id: &str,
        result_id: &str,
        generation: i64,
        items: &[(String, String)],
        at: i64,
    ) -> Result<Vec<i64>, StorageError> {
        let mut tx = self.write().await?;
        let mut ops = Vec::new();
        for (fingerprint, anchor) in items {
            let object: Option<i64> = sqlx::query_scalar(
                "INSERT INTO publication_objects (change_id, slot, kind, marker, desired_generation,
                     desired_result_id, fingerprint, anchor, updated_at)
                 VALUES ($1, $2, 'INLINE', $3, $4, $5, $6, $7, $8)
                 ON CONFLICT (change_id, slot) DO NOTHING RETURNING id",
            )
            .bind(change_id)
            .bind(format!("inline:{fingerprint}"))
            .bind(format!("sych:inline:{fingerprint}"))
            .bind(generation)
            .bind(result_id)
            .bind(fingerprint)
            .bind(anchor)
            .bind(at)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(object) = object else { continue };
            ops.push(
                sqlx::query_scalar(
                    "INSERT INTO publication_operations (object_id, run_id, result_id, generation,
                         state, next_action_at, created_at)
                     VALUES ($1, $2, $3, $4, 'PENDING', $5, $6) RETURNING id",
                )
                .bind(object)
                .bind(run_id)
                .bind(result_id)
                .bind(generation)
                .bind(at)
                .bind(at)
                .fetch_one(&mut *tx)
                .await?,
            );
        }
        tx.commit().await?;
        Ok(ops)
    }

    /// Queues a rewrite of delivered inline comments for a revision, rendered from its result;
    /// once per object and generation, so rendering the summary again queues nothing new.
    // shortcut: a comment created in this generation is not rewritten until the next one (the
    // operation key is the generation), so a dismiss shows on its comment from the next
    // revision; key the rewrite separately if that delay matters.
    pub async fn enqueue_inline_edits(
        &self,
        objects: &[i64],
        run_id: &str,
        result_id: &str,
        generation: i64,
        at: i64,
    ) -> Result<(), StorageError> {
        let mut tx = self.write().await?;
        for object in objects {
            sqlx::query(
                "UPDATE publication_objects SET desired_generation = $1, desired_result_id = $2,
                     updated_at = $3 WHERE id = $4",
            )
            .bind(generation)
            .bind(result_id)
            .bind(at)
            .bind(object)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO publication_operations (object_id, run_id, result_id, generation,
                     state, next_action_at, created_at)
                 VALUES ($1, $2, $3, $4, 'PENDING', $5, $6)
                 ON CONFLICT (object_id, generation) DO NOTHING",
            )
            .bind(object)
            .bind(run_id)
            .bind(result_id)
            .bind(generation)
            .bind(at)
            .bind(at)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Queues the later comments of a summary revision split into `parts` comments: objects
    /// `summary:{i}` for `2..=parts`, created once. A delivered one above `parts` takes the
    /// revision too and is rewritten as no longer used; an undelivered one there is dropped.
    /// Older unsent revisions of all of them are superseded. A revision older than the
    /// summary's latest queues nothing.
    pub async fn enqueue_summary_parts(
        &self,
        change_id: i64,
        run_id: &str,
        result_id: &str,
        generation: i64,
        parts: usize,
        at: i64,
    ) -> Result<(), StorageError> {
        let mut tx = self.write().await?;
        let latest: Option<i64> = sqlx::query_scalar(
            "SELECT desired_generation FROM publication_objects
             WHERE change_id = $1 AND slot = 'summary'",
        )
        .bind(change_id)
        .fetch_optional(&mut *tx)
        .await?;
        if latest.is_some_and(|latest| latest > generation) {
            return Ok(());
        }

        let mut queued = Vec::new();
        for i in 2..=parts {
            // A part a newer revision already took is left to it.
            let object: Option<i64> = sqlx::query_scalar(
                "INSERT INTO publication_objects (change_id, slot, kind, marker,
                     desired_generation, desired_result_id, updated_at)
                 VALUES ($1, $2, 'SUMMARY', $3, $4, $5, $6)
                 ON CONFLICT (change_id, slot) DO UPDATE SET
                     desired_generation = excluded.desired_generation,
                     desired_result_id = excluded.desired_result_id,
                     updated_at = excluded.updated_at
                 WHERE publication_objects.desired_generation <= excluded.desired_generation
                 RETURNING id",
            )
            .bind(change_id)
            .bind(format!("summary:{i}"))
            .bind(format!("sych:summary:{change_id}:{i}"))
            .bind(generation)
            .bind(result_id)
            .bind(at)
            .fetch_optional(&mut *tx)
            .await?;
            queued.extend(object);
        }

        let rows = sqlx::query(
            "SELECT id, slot, remote_id FROM publication_objects
             WHERE change_id = $1 AND kind = 'SUMMARY' AND slot LIKE 'summary:%'
                 AND desired_generation <= $2",
        )
        .bind(change_id)
        .bind(generation)
        .fetch_all(&mut *tx)
        .await?;
        let mut dropped = Vec::new();
        for r in &rows {
            let (id, slot, remote): (i64, String, Option<String>) = (r.get(0), r.get(1), r.get(2));
            let index = slot
                .strip_prefix("summary:")
                .and_then(|i| i.parse::<usize>().ok());
            if index.is_none_or(|i| i <= parts) {
                continue;
            }

            if remote.is_none() {
                dropped.push(id);
                continue;
            }

            sqlx::query(
                "UPDATE publication_objects SET desired_generation = $1, desired_result_id = $2,
                     updated_at = $3 WHERE id = $4",
            )
            .bind(generation)
            .bind(result_id)
            .bind(at)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            queued.push(id);
        }

        // Only older revisions are superseded: a stale render never cancels a newer one's parts.
        for object in queued.iter().chain(&dropped) {
            sqlx::query(
                "UPDATE publication_operations SET state = 'SUPERSEDED', finished_at = $1
                 WHERE object_id = $2 AND state = 'PENDING' AND generation < $3",
            )
            .bind(at)
            .bind(object)
            .bind(generation)
            .execute(&mut *tx)
            .await?;
        }

        for object in &queued {
            sqlx::query(
                "INSERT INTO publication_operations (object_id, run_id, result_id, generation,
                     state, next_action_at, created_at)
                 VALUES ($1, $2, $3, $4, 'PENDING', $5, $6)
                 ON CONFLICT (object_id, generation) DO NOTHING",
            )
            .bind(object)
            .bind(run_id)
            .bind(result_id)
            .bind(generation)
            .bind(at)
            .bind(at)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// `(fingerprint, rejected)` of the change's inline objects; `rejected` when the provider
    /// refused the position and nothing was delivered.
    pub async fn inline_objects(
        &self,
        change_id: i64,
    ) -> Result<Vec<(String, bool)>, StorageError> {
        let rows = sqlx::query(
            "SELECT p.fingerprint, CAST(CASE WHEN p.remote_id IS NULL AND EXISTS
                 (SELECT 1 FROM publication_operations o WHERE o.object_id = p.id
                     AND o.state = 'FAILED' AND o.last_error LIKE $2 || '%')
                 THEN 1 ELSE 0 END AS BIGINT)
             FROM publication_objects p WHERE p.change_id = $1 AND p.kind = 'INLINE'",
        )
        .bind(change_id)
        .bind(INVALID_ANCHOR)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .iter()
            .map(|r| (r.get(0), r.get::<i64, _>(1) != 0))
            .collect())
    }

    /// Queues the advisory check run of a failed server run, when its inputs ask for checks;
    /// a failure is shown as such, never as an empty success.
    pub async fn enqueue_failure_check(
        &self,
        run: &crate::RunHandle,
        at: i64,
    ) -> Result<Option<i64>, StorageError> {
        let mut tx = self.write().await?;
        let op = enqueue_check(&mut tx, &run.id.to_string(), "", at).await?;
        tx.commit().await?;
        Ok(op)
    }
}

/// The check object of the run's change and an operation for this generation, when the run's
/// inputs ask for checks.
pub(crate) async fn enqueue_check(
    tx: &mut Transaction<'_, Any>,
    run_id: &str,
    result_id: &str,
    at: i64,
) -> Result<Option<i64>, StorageError> {
    let row = sqlx::query("SELECT change_id, generation, inputs FROM runs WHERE id = $1")
        .bind(run_id)
        .fetch_one(&mut **tx)
        .await?;
    let (change_id, generation, inputs): (i64, i64, Option<String>) =
        (row.get(0), row.get(1), row.get(2));
    let (_, checks) = publication_flags(inputs.as_deref())?;
    if !checks {
        return Ok(None);
    }

    let object: i64 = sqlx::query(
        "INSERT INTO publication_objects (change_id, slot, kind, marker, desired_generation,
             desired_result_id, updated_at)
         VALUES ($1, 'check', 'CHECK', $2, $3, $4, $5)
         ON CONFLICT (change_id, slot) DO UPDATE SET desired_generation = excluded.desired_generation,
             desired_result_id = excluded.desired_result_id, updated_at = excluded.updated_at
         RETURNING id",
    )
    .bind(change_id)
    .bind(format!("sych:check:{change_id}"))
    .bind(generation)
    .bind(result_id)
    .bind(at)
    .fetch_one(&mut **tx)
    .await?
    .get(0);
    let op = sqlx::query_scalar(
        "INSERT INTO publication_operations (object_id, run_id, result_id, generation, state,
             next_action_at, created_at)
         VALUES ($1, $2, $3, $4, 'PENDING', $5, $6)
         ON CONFLICT (object_id, generation) DO NOTHING RETURNING id",
    )
    .bind(object)
    .bind(run_id)
    .bind(result_id)
    .bind(generation)
    .bind(at)
    .bind(at)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(op)
}

#[cfg(test)]
mod tests {
    use super::publication_flags;

    #[test]
    fn publication_requires_valid_stored_inputs() {
        assert_eq!(publication_flags(None).expect("no inputs"), (false, false));
        let mut inputs = serde_json::json!({
            "head_sha": "head",
            "base_sha": "base",
            "base_ref": "main",
            "fork": false,
            "trigger": {"kind": "CHANGED"}
        });
        assert_eq!(
            publication_flags(Some(&inputs.to_string())).expect("default flags"),
            (false, false)
        );
        inputs["publish"] = true.into();
        inputs["checks"] = true.into();
        assert_eq!(
            publication_flags(Some(&inputs.to_string())).expect("publication flags"),
            (true, true)
        );
        assert!(publication_flags(Some("{")).is_err());
        assert!(publication_flags(Some("{}")).is_err());
        inputs["checks"] = "true".into();
        assert!(publication_flags(Some(&inputs.to_string())).is_err());
    }
}
