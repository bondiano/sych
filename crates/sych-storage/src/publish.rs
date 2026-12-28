//! The publication outbox. Before any network write an operation is
//! `PUBLISHING` with its body, request digest, attempt id and fence; the reply and the observed
//! remote id commit together. A lost reply, a crash or a lost lease is `UNCERTAIN` — never
//! `PENDING` — and only reconciliation or an audited operator decision moves it on.

mod comments;
pub use comments::PublishedCommentRef;

use sqlx::Row;
use sqlx::any::AnyRow;
use sych_core::{Timestamp, sha256};
use uuid::Uuid;

use crate::{Partition, Storage, StorageError};

/// Attempts of one revision whose refusal was definite (rate limit, gate retry).
pub const MAX_PUBLISH_ATTEMPTS: i64 = 5;

/// What a publication object is on the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectKind {
    Summary,
    Inline,
    Check,
}

impl ObjectKind {
    /// The stored name, as logs and the outbox tables spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Summary => "SUMMARY",
            Self::Inline => "INLINE",
            Self::Check => "CHECK",
        }
    }

    fn stored(kind: &str) -> Result<Self, StorageError> {
        match kind {
            "SUMMARY" => Ok(Self::Summary),
            "INLINE" => Ok(Self::Inline),
            "CHECK" => Ok(Self::Check),
            other => Err(StorageError::Corrupt(format!(
                "publication object kind `{other}`"
            ))),
        }
    }
}

/// A claimed operation with what the publisher needs to render and send it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishClaim {
    pub op_id: i64,
    pub object_id: i64,
    pub kind: ObjectKind,
    pub fingerprint: Option<String>,
    /// The planned provider anchor of an inline comment, as JSON.
    pub anchor: Option<String>,
    pub change_id: i64,
    pub partition: Partition,
    pub slot: String,
    pub marker: String,
    pub remote_id: Option<String>,
    pub run_id: String,
    /// `None` for the check of a run that failed before it had a result.
    pub result_id: Option<String>,
    /// Whether the policy names `review.block_on` rules: as the run read it, else as the
    /// change's latest run that read one did; `None` when no run of the change got that far.
    pub block_on: Option<bool>,
    pub generation: i64,
    pub attempts: i64,
    pub owner: String,
    pub epoch: i64,
}

impl Storage {
    /// Claims the oldest due `PENDING` operation whose object has nothing in flight.
    pub async fn claim_publication(
        &self,
        owner: &str,
        lease_seconds: i64,
        now: Timestamp,
    ) -> Result<Option<PublishClaim>, StorageError> {
        let at = now.as_second();
        let mut tx = self.write().await?;
        let id: Option<i64> = sqlx::query_scalar(
            "UPDATE publication_operations SET owner = $1, lease_epoch = lease_epoch + 1,
                 lease_until = $2
             WHERE id = (SELECT o.id FROM publication_operations o
                 WHERE o.state = 'PENDING' AND o.next_action_at <= $3
                 AND NOT EXISTS (SELECT 1 FROM publication_operations b
                     WHERE b.object_id = o.object_id AND b.state IN ('PUBLISHING', 'UNCERTAIN'))
                 ORDER BY o.next_action_at, o.id LIMIT 1)
             RETURNING id",
        )
        .bind(owner)
        .bind(at + lease_seconds)
        .bind(at)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(id) = id else { return Ok(None) };
        let claim = claimed(&mut tx, id).await?;
        tx.commit().await?;
        Ok(Some(claim))
    }

    /// The change's other due `PENDING` inline operations of `c`'s generation that have no
    /// comment yet, claimed for the same owner so one review carries them all; by operation id,
    /// the order the plan queued them in.
    pub async fn claim_inline_siblings(
        &self,
        c: &PublishClaim,
        lease_seconds: i64,
        now: Timestamp,
    ) -> Result<Vec<PublishClaim>, StorageError> {
        let at = now.as_second();
        let mut tx = self.write().await?;
        let mut ids: Vec<i64> = sqlx::query_scalar(
            "UPDATE publication_operations SET owner = $1, lease_epoch = lease_epoch + 1,
                 lease_until = $2
             WHERE id IN (SELECT o.id FROM publication_operations o
                 JOIN publication_objects p ON p.id = o.object_id
                 WHERE p.change_id = $3 AND p.kind = 'INLINE' AND p.remote_id IS NULL
                 AND o.generation = $4 AND o.state = 'PENDING' AND o.next_action_at <= $5
                 AND o.id <> $6
                 AND NOT EXISTS (SELECT 1 FROM publication_operations b
                     WHERE b.object_id = o.object_id AND b.state IN ('PUBLISHING', 'UNCERTAIN')))
             RETURNING id",
        )
        .bind(&c.owner)
        .bind(at + lease_seconds)
        .bind(c.change_id)
        .bind(c.generation)
        .bind(at)
        .bind(c.op_id)
        .fetch_all(&mut *tx)
        .await?;
        ids.sort_unstable();
        let mut claims = Vec::with_capacity(ids.len());
        for id in ids {
            claims.push(claimed(&mut tx, id).await?);
        }
        tx.commit().await?;
        Ok(claims)
    }

    /// The local gate before a write: the operation is still the change's desired generation
    /// and the change is open as last read from the API. `Err` names why it is not.
    pub async fn publication_gate(
        &self,
        c: &PublishClaim,
    ) -> Result<Result<(), String>, StorageError> {
        let r = sqlx::query(
            "SELECT c.desired_generation, coalesce(c.scm_state, 'OPEN') FROM changes c WHERE c.id = $1",
        )
        .bind(c.change_id)
        .fetch_one(self.pool())
        .await?;
        let (desired, scm): (i64, String) = (r.get(0), r.get(1));
        Ok(if desired != c.generation {
            Err("SUPERSEDED".into())
        } else if !matches!(scm.as_str(), "OPEN" | "DRAFT") {
            Err(scm)
        } else {
            Ok(())
        })
    }

    /// `PENDING` → `PUBLISHING` with the exact body, before the network write; fenced.
    /// Returns the attempt id, or `None` when the claim is stale.
    pub async fn begin_publishing(
        &self,
        c: &PublishClaim,
        body: &str,
        now: Timestamp,
    ) -> Result<Option<String>, StorageError> {
        let attempt = Uuid::now_v7().to_string();
        let digest = sha256(
            format!(
                "{}\n{}\n{body}",
                c.slot,
                c.remote_id.as_deref().unwrap_or("")
            )
            .as_bytes(),
        );
        let mut tx = self.write().await?;
        let done = sqlx::query(
            "UPDATE publication_operations SET state = 'PUBLISHING', body = $1, request_digest = $2,
                 attempt_id = $3, attempts = attempts + 1
             WHERE id = $4 AND owner = $5 AND lease_epoch = $6 AND state = 'PENDING' AND lease_until >= $7",
        )
        .bind(body)
        .bind(digest.to_string())
        .bind(&attempt)
        .bind(c.op_id)
        .bind(&c.owner)
        .bind(c.epoch)
        .bind(now.as_second())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((done.rows_affected() == 1).then_some(attempt))
    }

    /// The reply arrived: delivery and the observed object commit together.
    pub async fn publication_delivered(
        &self,
        c: &PublishClaim,
        remote_id: &str,
        body: &str,
        now: Timestamp,
    ) -> Result<(), StorageError> {
        let at = now.as_second();
        let mut tx = self.write().await?;
        sqlx::query(
            "UPDATE publication_operations SET state = 'DELIVERED', remote_id = $1, finished_at = $2
             WHERE id = $3 AND state IN ('PUBLISHING', 'UNCERTAIN')",
        )
        .bind(remote_id)
        .bind(at)
        .bind(c.op_id)
        .execute(&mut *tx)
        .await?;
        observe(&mut tx, c.object_id, remote_id, c.generation, body, at).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The outcome is unknown: reconcile until `window` passes, never resend blindly.
    pub async fn publication_uncertain(
        &self,
        op_id: i64,
        error: &str,
        window: i64,
        now: Timestamp,
    ) -> Result<(), StorageError> {
        let at = now.as_second();
        let mut tx = self.write().await?;
        sqlx::query(
            "UPDATE publication_operations SET state = 'UNCERTAIN', last_error = $1,
                 reconcile_deadline = coalesce(reconcile_deadline, $2), next_action_at = $3
             WHERE id = $4 AND state = 'PUBLISHING'",
        )
        .bind(error)
        .bind(at + window)
        .bind(at)
        .bind(op_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// A definite refusal or a gate that is not open yet: back to `PENDING` at `retry_at`, or
    /// `FAILED` past the attempt bound.
    pub async fn publication_retry(
        &self,
        c: &PublishClaim,
        error: &str,
        retry_at: i64,
    ) -> Result<(), StorageError> {
        let mut tx = self.write().await?;
        sqlx::query(
            "UPDATE publication_operations SET
                 state = CASE WHEN attempts >= $1 THEN 'FAILED' ELSE 'PENDING' END,
                 owner = NULL, last_error = $2, next_action_at = $3
             WHERE id = $4 AND state IN ('PENDING', 'PUBLISHING')",
        )
        .bind(MAX_PUBLISH_ATTEMPTS)
        .bind(error)
        .bind(retry_at)
        .bind(c.op_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// An operation that failed before anything was sent (its body could not be rendered, say):
    /// counted like a send, so one that always fails ends `FAILED` instead of being claimed first
    /// on every tick. Fenced.
    pub async fn publication_unsent(
        &self,
        c: &PublishClaim,
        error: &str,
        retry_at: i64,
    ) -> Result<(), StorageError> {
        let mut tx = self.write().await?;
        sqlx::query(
            "UPDATE publication_operations SET attempts = attempts + 1,
                 state = CASE WHEN attempts + 1 >= $1 THEN 'FAILED' ELSE 'PENDING' END,
                 owner = NULL, last_error = $2, next_action_at = $3
             WHERE id = $4 AND owner = $5 AND lease_epoch = $6 AND state = 'PENDING'",
        )
        .bind(MAX_PUBLISH_ATTEMPTS)
        .bind(error)
        .bind(retry_at)
        .bind(c.op_id)
        .bind(&c.owner)
        .bind(c.epoch)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Ends an operation that must not be sent (`FAILED`, `CANCELLED`, `SUPERSEDED`).
    pub async fn publication_end(
        &self,
        op_id: i64,
        state: &str,
        reason: &str,
        now: Timestamp,
    ) -> Result<(), StorageError> {
        let mut tx = self.write().await?;
        sqlx::query(
            "UPDATE publication_operations SET state = $1, last_error = $2, finished_at = $3
             WHERE id = $4 AND state IN ('PENDING', 'PUBLISHING')",
        )
        .bind(state)
        .bind(reason)
        .bind(now.as_second())
        .bind(op_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// `PUBLISHING` with an expired lease: the request may have left, so it is `UNCERTAIN`.
    pub async fn reap_publications(
        &self,
        window: i64,
        now: Timestamp,
    ) -> Result<u64, StorageError> {
        let at = now.as_second();
        let mut tx = self.write().await?;
        let done = sqlx::query(
            "UPDATE publication_operations SET state = 'UNCERTAIN', last_error = 'lease lost while publishing',
                 reconcile_deadline = $1, next_action_at = $2
             WHERE state = 'PUBLISHING' AND lease_until < $3",
        )
        .bind(at + window)
        .bind(at)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected())
    }

    /// The remote object was deleted by someone: the next revision creates it again, which
    /// is safe because its absence is known, not guessed.
    pub async fn forget_remote(&self, object_id: i64) -> Result<(), StorageError> {
        let mut tx = self.write().await?;
        sqlx::query("UPDATE publication_objects SET remote_id = NULL WHERE id = $1")
            .bind(object_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The body last delivered for `object_id`.
    pub async fn delivered_body(&self, object_id: i64) -> Result<Option<String>, StorageError> {
        Ok(sqlx::query_scalar(
            "SELECT body FROM publication_operations WHERE object_id = $1 AND state = 'DELIVERED'
             ORDER BY id DESC LIMIT 1",
        )
        .bind(object_id)
        .fetch_optional(self.pool())
        .await?
        .flatten())
    }

    /// Delivered comments with the body last sent, for detecting a late older write.
    pub async fn delivered_objects(&self) -> Result<Vec<(i64, i64, String, String)>, StorageError> {
        let rows = sqlx::query(
            "SELECT p.id, p.change_id, p.remote_id, o.body FROM publication_objects p
             JOIN publication_operations o ON o.id = (SELECT max(id) FROM publication_operations
                 WHERE object_id = p.id AND state = 'DELIVERED')
             WHERE p.remote_id IS NOT NULL AND p.kind = 'SUMMARY'
                 AND NOT EXISTS (SELECT 1 FROM publication_operations b WHERE b.object_id = p.id
                     AND b.state IN ('PENDING', 'PUBLISHING', 'UNCERTAIN'))",
        )
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .iter()
            .map(|r| {
                (
                    r.get(0),
                    r.get(1),
                    r.get(2),
                    r.get::<Option<String>, _>(3).unwrap_or_default(),
                )
            })
            .collect())
    }
}

/// A claim from the columns `claimed` and `delivered_summary` select, in their order. The
/// outbox stores an empty result id for the check of a failed run.
pub(crate) fn claim_row(r: &AnyRow) -> Result<PublishClaim, StorageError> {
    let result_id: String = r.get(9);
    Ok(PublishClaim {
        op_id: r.get(0),
        object_id: r.get(1),
        kind: ObjectKind::stored(r.get(14))?,
        fingerprint: r.get(15),
        anchor: r.get(16),
        change_id: r.get(2),
        partition: Partition {
            tenant_id: r.get(3),
            access_scope: r.get(4),
        },
        slot: r.get(5),
        marker: r.get(6),
        remote_id: r.get(7),
        run_id: r.get(8),
        result_id: (!result_id.is_empty()).then_some(result_id),
        generation: r.get(10),
        attempts: r.get(11),
        owner: r.get(12),
        epoch: r.get(13),
        block_on: r.get::<Option<i64>, _>(17).map(|b| b != 0),
    })
}

/// `PublishClaim::block_on` of operation `o` on object `p`: the run's own flag, else the latest
/// one its change recorded.
macro_rules! run_block_on {
    () => {
        "coalesce((SELECT r.block_on FROM runs r WHERE r.id = o.run_id),
             (SELECT r.block_on FROM runs r WHERE r.change_id = p.change_id
                 AND r.block_on IS NOT NULL ORDER BY r.generation DESC LIMIT 1))"
    };
}

/// The claim of operation `id` as the publisher needs it.
async fn claimed(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    id: i64,
) -> Result<PublishClaim, StorageError> {
    let r = sqlx::query(concat!(
        "SELECT o.id, o.object_id, p.change_id, c.tenant_id, c.access_scope, p.slot, p.marker,
             p.remote_id, o.run_id, o.result_id, o.generation, o.attempts, o.owner, o.lease_epoch,
             p.kind, p.fingerprint, p.anchor, ",
        run_block_on!(),
        "
         FROM publication_operations o JOIN publication_objects p ON p.id = o.object_id
         JOIN changes c ON c.id = p.change_id WHERE o.id = $1"
    ))
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    claim_row(&r)
}

pub(crate) async fn observe(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    object_id: i64,
    remote_id: &str,
    generation: i64,
    body: &str,
    at: i64,
) -> Result<(), StorageError> {
    sqlx::query(
        "UPDATE publication_objects SET remote_id = $1, observed_generation = $2,
             observed_body_sha256 = $3, updated_at = $4,
             relevance = CASE WHEN $5 >= (SELECT desired_generation FROM changes c
                 WHERE c.id = publication_objects.change_id) THEN 'CURRENT' ELSE 'STALE' END
         WHERE id = $6",
    )
    .bind(remote_id)
    .bind(generation)
    .bind(sha256(body.as_bytes()).to_string())
    .bind(at)
    .bind(generation)
    .bind(object_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

impl Storage {
    /// The delivered operation of a change's summary, its first comment when split, shaped as a
    /// claim for re-rendering.
    pub async fn delivered_summary(
        &self,
        change_id: i64,
    ) -> Result<Option<PublishClaim>, StorageError> {
        let r = sqlx::query(concat!(
            "SELECT o.id, o.object_id, p.change_id, c.tenant_id, c.access_scope, p.slot, p.marker,
                 p.remote_id, o.run_id, o.result_id, o.generation, o.attempts,
                 coalesce(o.owner, ''), o.lease_epoch, p.kind, p.fingerprint, p.anchor, ",
            run_block_on!(),
            "
             FROM publication_operations o JOIN publication_objects p ON p.id = o.object_id
             JOIN changes c ON c.id = p.change_id
             WHERE p.change_id = $1 AND p.slot = 'summary' AND o.state = 'DELIVERED'
             ORDER BY o.id DESC LIMIT 1"
        ))
        .bind(change_id)
        .fetch_optional(self.pool())
        .await?;
        r.map(|r| claim_row(&r)).transpose()
    }

    /// Records the body a delivered operation now carries remotely, so verification compares
    /// against it.
    pub async fn record_body(&self, op_id: i64, body: &str) -> Result<(), StorageError> {
        let mut tx = self.write().await?;
        sqlx::query(
            "UPDATE publication_operations SET body = $1 WHERE id = $2 AND state = 'DELIVERED'",
        )
        .bind(body)
        .bind(op_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_reads_back_as_stored_and_an_unknown_one_is_corrupt() {
        for kind in [ObjectKind::Summary, ObjectKind::Inline, ObjectKind::Check] {
            assert_eq!(ObjectKind::stored(kind.as_str()).ok(), Some(kind));
        }
        assert!(matches!(
            ObjectKind::stored("REVIEW"),
            Err(StorageError::Corrupt(_))
        ));
    }
}
