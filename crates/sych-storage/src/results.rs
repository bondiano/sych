//! Looking up saved results and dismissed findings across revisions of a change.

use sqlx::Row;
use sqlx::any::AnyRow;
use sych_core::publication::DismissedFinding;
use sych_core::schedule::RunInputs;
use sych_core::{ResultId, ReviewResult, RunId};

use crate::lineage::category;
use crate::{Partition, Storage, StorageError};

impl Storage {
    /// The run that saved `result` for this tenant, if any.
    pub async fn run_of_result(
        &self,
        tenant_id: &str,
        result: ResultId,
    ) -> Result<Option<RunId>, StorageError> {
        let row = sqlx::query("SELECT id FROM runs WHERE result_id = $1 AND tenant_id = $2")
            .bind(result.to_string())
            .bind(tenant_id)
            .fetch_optional(&self.pool)
            .await?;
        row.map(|r| {
            let id: String = r.get(0);
            id.parse()
                .map(RunId)
                .map_err(|_| StorageError::Corrupt(format!("run id {id}")))
        })
        .transpose()
    }

    /// The newest completed review result of `change_id`, if any.
    pub async fn latest_completed_result(
        &self,
        tenant_id: &str,
        change_id: i64,
    ) -> Result<Option<ReviewResult>, StorageError> {
        let Some((run, _)) = self
            .latest_completed_review_run(tenant_id, change_id)
            .await?
        else {
            return Ok(None);
        };
        self.load_result(tenant_id, run).await.map(Some)
    }

    /// The newest completed `REVIEW` run of `change_id` and its parsed `inputs` (when stored).
    pub async fn latest_completed_review_run(
        &self,
        tenant_id: &str,
        change_id: i64,
    ) -> Result<Option<(RunId, Option<RunInputs>)>, StorageError> {
        let row = sqlx::query(
            "SELECT id, inputs FROM runs
             WHERE change_id = $1 AND tenant_id = $2 AND mode = 'REVIEW' AND state = 'COMPLETED'
             ORDER BY generation DESC LIMIT 1",
        )
        .bind(change_id)
        .bind(tenant_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let id: String = row.get(0);
        let run = id
            .parse()
            .map(RunId)
            .map_err(|_| StorageError::Corrupt(format!("run id {id}")))?;
        let inputs = row
            .get::<Option<String>, _>(1)
            .map(|raw| serde_json::from_str::<RunInputs>(&raw))
            .transpose()?;
        Ok(Some((run, inputs)))
    }

    /// The newest completed review run of the change `change_key` in `partition`: the run a
    /// local review of the same change reuses answers from.
    pub async fn latest_completed_run(
        &self,
        partition: &Partition,
        change_key: &str,
    ) -> Result<Option<RunId>, StorageError> {
        let id: Option<String> = sqlx::query_scalar(
            "SELECT r.id FROM runs r JOIN changes c ON c.id = r.change_id
             WHERE c.tenant_id = $1 AND c.access_scope = $2 AND c.change_key = $3
                 AND r.mode = 'REVIEW' AND r.state = 'COMPLETED'
             ORDER BY r.generation DESC LIMIT 1",
        )
        .bind(&partition.tenant_id)
        .bind(&partition.access_scope)
        .bind(change_key)
        .fetch_optional(&self.pool)
        .await?;
        id.map(|id| {
            id.parse()
                .map(RunId)
                .map_err(|_| StorageError::Corrupt(format!("run id {id}")))
        })
        .transpose()
    }

    /// Whether `run` is a run of `partition`.
    pub async fn run_in_partition(
        &self,
        partition: &Partition,
        run: RunId,
    ) -> Result<bool, StorageError> {
        let found: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM runs WHERE id = $1 AND tenant_id = $2 AND access_scope = $3",
        )
        .bind(run.to_string())
        .bind(&partition.tenant_id)
        .bind(&partition.access_scope)
        .fetch_optional(&self.pool)
        .await?;
        Ok(found.is_some())
    }

    /// The `change_key` of `run` if it belongs to `partition`.
    pub async fn run_change_key(
        &self,
        partition: &Partition,
        run: RunId,
    ) -> Result<Option<String>, StorageError> {
        let key: Option<String> = sqlx::query_scalar(
            "SELECT c.change_key FROM runs r JOIN changes c ON c.id = r.change_id
             WHERE r.id = $1 AND r.tenant_id = $2 AND r.access_scope = $3",
        )
        .bind(run.to_string())
        .bind(&partition.tenant_id)
        .bind(&partition.access_scope)
        .fetch_optional(&self.pool)
        .await?;
        Ok(key)
    }

    /// Completed project review runs of `partition`, newest first, excluding `exclude` if set.
    pub async fn completed_project_runs(
        &self,
        partition: &Partition,
        exclude: Option<RunId>,
        limit: i64,
    ) -> Result<Vec<RunId>, StorageError> {
        let exclude = exclude.map(|id| id.to_string()).unwrap_or_default();
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT r.id FROM runs r JOIN changes c ON c.id = r.change_id
             WHERE c.tenant_id = $1 AND c.access_scope = $2 AND c.change_key LIKE 'project:%'
                 AND r.mode = 'REVIEW' AND r.state = 'COMPLETED' AND r.id <> $3
             ORDER BY COALESCE(r.finished_at, r.created_at) DESC, r.id DESC
             LIMIT $4",
        )
        .bind(&partition.tenant_id)
        .bind(&partition.access_scope)
        .bind(exclude)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|id| {
                id.parse()
                    .map(RunId)
                    .map_err(|_| StorageError::Corrupt(format!("run id {id}")))
            })
            .collect()
    }

    /// Dismissed findings of `change_id`, each with its primary anchor span and latest dismissal
    /// rationale from `feedback`.
    pub async fn dismissed_findings(
        &self,
        change_id: i64,
    ) -> Result<Vec<DismissedFinding>, StorageError> {
        let rows = sqlx::query(
            "SELECT f.fingerprint, f.category, f.rule_id, f.path, f.start_line, f.end_line,
                    f.title,
                    (SELECT fb.rationale FROM feedback fb
                     WHERE fb.finding_id = f.id
                       AND fb.judgement IN ('FALSE_POSITIVE', 'WONT_FIX')
                     ORDER BY fb.id DESC LIMIT 1)
             FROM findings f
             WHERE f.change_id = $1 AND f.state = 'DISMISSED'
             ORDER BY f.id",
        )
        .bind(change_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(dismissed).collect())
    }

    /// The newest `limit` findings of other merged changes of `change_id`'s repository whose
    /// latest dismissal, recorded at `since` or later, is `FALSE_POSITIVE` with a rationale and a
    /// path. A `WONT_FIX` ("not now") on one change says nothing about the next.
    pub async fn repository_dismissals(
        &self,
        change_id: i64,
        since: i64,
        limit: i64,
    ) -> Result<Vec<DismissedFinding>, StorageError> {
        let rows = sqlx::query(
            "SELECT f.fingerprint, f.category, f.rule_id, f.path, f.start_line, f.end_line,
                    f.title, fb.rationale
             FROM changes this
             JOIN changes c ON c.repository_id = this.repository_id
                 AND c.tenant_id = this.tenant_id AND c.id <> this.id
             JOIN findings f ON f.change_id = c.id
             JOIN feedback fb ON fb.id = (SELECT max(n.id) FROM feedback n
                 WHERE n.finding_id = f.id AND n.judgement IN ('FALSE_POSITIVE', 'WONT_FIX'))
             WHERE this.id = $1 AND c.scm_state = 'MERGED' AND f.state = 'DISMISSED'
                 AND f.path IS NOT NULL AND fb.judgement = 'FALSE_POSITIVE' AND fb.at >= $2
                 AND TRIM(fb.rationale) <> ''
             ORDER BY fb.at DESC, fb.id DESC LIMIT $3",
        )
        .bind(change_id)
        .bind(since)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(dismissed).collect())
    }
}

fn dismissed(r: &AnyRow) -> DismissedFinding {
    DismissedFinding {
        fingerprint: r.get(0),
        category: category(&r.get::<String, _>(1)),
        rule_id: r.get(2),
        path: r.get(3),
        start_line: r
            .get::<Option<i64>, _>(4)
            .and_then(|n| u32::try_from(n).ok()),
        end_line: r
            .get::<Option<i64>, _>(5)
            .and_then(|n| u32::try_from(n).ok()),
        title: r.get(6),
        rationale: r.get(7),
    }
}
