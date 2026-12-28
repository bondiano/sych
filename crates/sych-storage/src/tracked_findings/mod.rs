//! Backend-neutral persistence, idempotent deduplication, reconciliation updates, and read models
//! for repository-level tracked findings (`#365`) on both `SQLite` and `PostgreSQL`.

mod write;

use serde_json::json;
use sqlx::any::AnyRow;
use sqlx::{Any, Row, Transaction};
use sych_core::api::{
    TrackedFindingCounts, TrackedFindingListResponse, TrackedFindingObservation,
    TrackedFindingSummary,
};
use sych_core::tracked_findings::{
    TrackedCheckOutcome, TrackedDecision, TrackedFindingState, TrackedObservationKind,
    TrackedPrior, TrackedSourceKind,
};

use crate::audit::Audit;
use crate::lineage::category;
use crate::views::{page, repository};
use crate::{Partition, Storage, StorageError, Visibility};

/// Input for recording an open confirmed defect or rule violation carried by a merged PR.
#[derive(Debug, Clone)]
pub struct MergedTrackedInput<'a> {
    pub partition: &'a Partition,
    pub repository_id: i64,
    pub target_branch: &'a str,
    pub fingerprint: &'a str,
    pub category: &'a str,
    pub severity: &'a str,
    pub title: &'a str,
    pub rule_id: Option<&'a str>,
    pub rule_version: Option<i64>,
    pub path: Option<&'a str>,
    pub start_line: Option<i64>,
    pub end_line: Option<i64>,
    pub change_id: i64,
    pub change_number: Option<i64>,
    pub run_id: &'a str,
    pub finding_id: &'a str,
    pub finding_row_id: Option<i64>,
    pub head_sha: &'a str,
    pub merge_commit_sha: Option<&'a str>,
    pub evidence_ids: &'a [String],
    pub seen_at: i64,
}

/// Input for applying a reconciliation decision to an open tracked finding.
#[derive(Debug, Clone)]
pub struct TrackedDecisionInput<'a> {
    pub tracked_finding_id: i64,
    pub source_kind: TrackedSourceKind,
    pub dedup_key: &'a str,
    pub change_id: Option<i64>,
    pub change_number: Option<i64>,
    pub run_id: Option<&'a str>,
    pub head_sha: Option<&'a str>,
    pub merge_commit_sha: Option<&'a str>,
    pub rule_version: Option<i64>,
    pub decision: TrackedDecision,
    pub at: i64,
}

/// Filters for `GET /v1/tracked-findings`.
#[derive(Debug, Clone, Default)]
pub struct TrackedFindingFilter {
    pub repository_id: Option<i64>,
    pub target_branch: Option<String>,
    pub state: Option<TrackedFindingState>,
    pub severity: Option<String>,
    pub category: Option<String>,
    pub rule_id: Option<String>,
    pub path: Option<String>,
    pub before: Option<i64>,
    pub limit: i64,
}

macro_rules! tracked_summary_select {
    () => {
        "SELECT t.id, r.id, r.connection_id, r.full_name, t.target_branch, t.fingerprint, t.state,
             t.category, t.severity, t.title, t.rule_id, t.rule_version, t.path, t.start_line,
             t.end_line, t.first_change_id, t.first_change_number, t.first_run_id,
             t.first_finding_id, t.first_finding_row_id, t.first_head_sha,
             t.first_merge_commit_sha, t.first_evidence_json, t.first_seen_at, t.last_checked_at,
             t.last_checked_run_id, t.last_checked_change_id, t.last_checked_change_number,
             t.last_check_outcome, t.last_check_reason, t.proposed_fix_change_id,
             t.proposed_fix_change_number, t.proposed_fix_run_id, t.proposed_fix_basis,
             t.proposed_fix_at, t.resolved_change_id, t.resolved_change_number, t.resolved_run_id,
             t.resolved_head_sha, t.resolved_merge_commit_sha, t.resolved_basis,
             t.resolved_evidence_json, t.resolved_at, t.accepted_by, t.accepted_reason,
             t.accepted_at, t.updated_at
         FROM tracked_findings t
         JOIN repositories r ON r.id = t.repository_id
         WHERE t.tenant_id = $1 AND "
    };
}

fn decode_evidence(raw: &str, label: &str) -> Result<Vec<String>, StorageError> {
    serde_json::from_str(raw).map_err(|e| StorageError::Corrupt(format!("{label}: {e}")))
}

fn decode_summary(r: &AnyRow, now: i64) -> Result<TrackedFindingSummary, StorageError> {
    let state_raw: String = r.get(6);
    let state = TrackedFindingState::parse_stored(&state_raw)
        .ok_or_else(|| StorageError::Corrupt(format!("tracked_findings.state `{state_raw}`")))?;
    let outcome_raw: String = r.get(28);
    let last_check_outcome = TrackedCheckOutcome::parse_stored(&outcome_raw).ok_or_else(|| {
        StorageError::Corrupt(format!(
            "tracked_findings.last_check_outcome `{outcome_raw}`"
        ))
    })?;
    let first_seen_at: i64 = r.get(23);
    let resolved_at: Option<i64> = r.get(42);
    let accepted_at: Option<i64> = r.get(45);
    let age_end = match state {
        TrackedFindingState::Open => now,
        TrackedFindingState::Resolved | TrackedFindingState::Obsolete => resolved_at.unwrap_or(now),
        TrackedFindingState::AcceptedRisk => accepted_at.unwrap_or(now),
    };
    let age_seconds = age_end.saturating_sub(first_seen_at).max(0);
    let first_evidence_raw: String = r.get(22);
    let resolved_evidence_raw: String = r.get(41);

    Ok(TrackedFindingSummary {
        id: r.get(0),
        repository: repository(r, 1),
        target_branch: r.get(4),
        fingerprint: r.get(5),
        state,
        category: r.get(7),
        severity: r.get(8),
        title: r.get(9),
        rule_id: r.get(10),
        rule_version: r.get(11),
        path: r.get(12),
        start_line: r.get(13),
        end_line: r.get(14),
        first_change_id: r.get(15),
        first_change_number: r.get(16),
        first_run_id: r.get(17),
        first_finding_id: r.get(18),
        first_finding_row_id: r.get(19),
        first_head_sha: r.get(20),
        first_merge_commit_sha: r.get(21),
        first_evidence_ids: decode_evidence(&first_evidence_raw, "first_evidence_json")?,
        first_seen_at,
        age_seconds,
        last_checked_at: r.get(24),
        last_checked_run_id: r.get(25),
        last_checked_change_id: r.get(26),
        last_checked_change_number: r.get(27),
        last_check_outcome,
        last_check_reason: r.get(29),
        proposed_fix_change_id: r.get(30),
        proposed_fix_change_number: r.get(31),
        proposed_fix_run_id: r.get(32),
        proposed_fix_basis: r.get(33),
        proposed_fix_at: r.get(34),
        resolved_change_id: r.get(35),
        resolved_change_number: r.get(36),
        resolved_run_id: r.get(37),
        resolved_head_sha: r.get(38),
        resolved_merge_commit_sha: r.get(39),
        resolved_basis: r.get(40),
        resolved_evidence_ids: decode_evidence(&resolved_evidence_raw, "resolved_evidence_json")?,
        resolved_at,
        accepted_by: r.get(43),
        accepted_reason: r.get(44),
        accepted_at,
        updated_at: r.get(46),
    })
}

fn decode_observation(r: &AnyRow) -> Result<TrackedFindingObservation, StorageError> {
    let kind_raw: String = r.get(1);
    let kind = TrackedObservationKind::parse_stored(&kind_raw).ok_or_else(|| {
        StorageError::Corrupt(format!("tracked_finding_observations.kind `{kind_raw}`"))
    })?;
    let source_raw: String = r.get(2);
    let source_kind = TrackedSourceKind::parse_stored(&source_raw).ok_or_else(|| {
        StorageError::Corrupt(format!(
            "tracked_finding_observations.source_kind `{source_raw}`"
        ))
    })?;
    let outcome_raw: String = r.get(11);
    let outcome = TrackedCheckOutcome::parse_stored(&outcome_raw).ok_or_else(|| {
        StorageError::Corrupt(format!(
            "tracked_finding_observations.outcome `{outcome_raw}`"
        ))
    })?;
    let evidence_raw: String = r.get(14);

    Ok(TrackedFindingObservation {
        id: r.get(0),
        kind,
        source_kind,
        change_id: r.get(3),
        change_number: r.get(4),
        run_id: r.get(5),
        finding_id: r.get(6),
        finding_row_id: r.get(7),
        head_sha: r.get(8),
        merge_commit_sha: r.get(9),
        rule_version: r.get(10),
        outcome,
        reason: r.get(12),
        actor: r.get(13),
        evidence_ids: decode_evidence(&evidence_raw, "tracked_finding_observations.evidence_json")?,
        at: r.get(15),
    })
}

fn like_contains(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len() + 2);
    escaped.push('%');
    for ch in raw.chars() {
        if matches!(ch, '!' | '%' | '_') {
            escaped.push('!');
        }

        escaped.push(ch);
    }
    escaped.push('%');
    escaped
}

use write::insert_observation;

async fn fetch_summary_tx(
    tx: &mut Transaction<'_, Any>,
    v: Visibility<'_>,
    id: i64,
    now: i64,
) -> Result<TrackedFindingSummary, StorageError> {
    let row = sqlx::query(concat!(
        tracked_summary_select!(),
        visible!("r.id", "$2"),
        " AND t.id = $3"
    ))
    .bind(v.tenant_id)
    .bind(v.set())
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    decode_summary(&row, now)
}

impl Storage {
    /// Open repository tracked findings for `(partition, repository_id, target_branch)`.
    pub async fn open_tracked_findings(
        &self,
        partition: &Partition,
        repository_id: i64,
        target_branch: &str,
    ) -> Result<Vec<TrackedPrior>, StorageError> {
        let rows = sqlx::query(
            "SELECT id, fingerprint, category, rule_id, rule_version, path, proposed_fix_change_id
             FROM tracked_findings
             WHERE tenant_id = $1 AND repository_id = $2 AND access_scope = $3
               AND target_branch = $4 AND state = 'OPEN'
             ORDER BY id",
        )
        .bind(&partition.tenant_id)
        .bind(repository_id)
        .bind(&partition.access_scope)
        .bind(target_branch)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .iter()
            .map(|r| TrackedPrior {
                id: r.get(0),
                fingerprint: r.get(1),
                category: category(&r.get::<String, _>(2)),
                rule_id: r.get(3),
                rule_version: r
                    .get::<Option<i64>, _>(4)
                    .and_then(|v| u32::try_from(v).ok()),
                path: r.get(5),
                proposed_fix_change_id: r.get(6),
            })
            .collect())
    }

    /// Filterable list of tracked findings with consistent counts across the same visibility and
    /// non-state filters.
    pub async fn tracked_findings(
        &self,
        v: Visibility<'_>,
        f: &TrackedFindingFilter,
        now: i64,
    ) -> Result<TrackedFindingListResponse, StorageError> {
        let state_text = f.state.map(|s| s.as_str().to_owned());
        let path_like = f
            .path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(like_contains);
        let vis = v.set();

        let counts_row = sqlx::query(concat!(
            "SELECT
                 CAST(COUNT(*) AS BIGINT),
                 CAST(COALESCE(SUM(CASE WHEN t.state = 'OPEN' THEN 1 ELSE 0 END), 0) AS BIGINT),
                 CAST(COALESCE(SUM(CASE WHEN t.state = 'OPEN' AND t.proposed_fix_change_id IS NOT NULL THEN 1 ELSE 0 END), 0) AS BIGINT),
                 CAST(COALESCE(SUM(CASE WHEN t.state = 'RESOLVED' THEN 1 ELSE 0 END), 0) AS BIGINT),
                 CAST(COALESCE(SUM(CASE WHEN t.state = 'OBSOLETE' THEN 1 ELSE 0 END), 0) AS BIGINT),
                 CAST(COALESCE(SUM(CASE WHEN t.state = 'ACCEPTED_RISK' THEN 1 ELSE 0 END), 0) AS BIGINT)
             FROM tracked_findings t
             JOIN repositories r ON r.id = t.repository_id
             WHERE t.tenant_id = $1 AND ",
            visible!("r.id", "$2"),
            " AND (CAST($3 AS BIGINT) IS NULL OR r.id = $3)
              AND (CAST($4 AS TEXT) IS NULL OR t.target_branch = $4)
              AND (CAST($5 AS TEXT) IS NULL OR t.severity = $5)
              AND (CAST($6 AS TEXT) IS NULL OR t.category = $6)
              AND (CAST($7 AS TEXT) IS NULL OR t.rule_id = $7)
              AND (CAST($8 AS TEXT) IS NULL OR (t.path IS NOT NULL AND t.path LIKE $8 ESCAPE '!'))"
        ))
        .bind(v.tenant_id)
        .bind(&vis)
        .bind(f.repository_id)
        .bind(&f.target_branch)
        .bind(&f.severity)
        .bind(&f.category)
        .bind(&f.rule_id)
        .bind(&path_like)
        .fetch_one(self.pool())
        .await?;

        let counts = TrackedFindingCounts {
            total: counts_row.get(0),
            open: counts_row.get(1),
            with_proposed_fix: counts_row.get(2),
            resolved: counts_row.get(3),
            obsolete: counts_row.get(4),
            accepted_risk: counts_row.get(5),
        };

        let rows = sqlx::query(concat!(
            tracked_summary_select!(),
            visible!("r.id", "$2"),
            " AND (CAST($3 AS BIGINT) IS NULL OR r.id = $3)
              AND (CAST($4 AS TEXT) IS NULL OR t.target_branch = $4)
              AND (CAST($5 AS TEXT) IS NULL OR t.state = $5)
              AND (CAST($6 AS TEXT) IS NULL OR t.severity = $6)
              AND (CAST($7 AS TEXT) IS NULL OR t.category = $7)
              AND (CAST($8 AS TEXT) IS NULL OR t.rule_id = $8)
              AND (CAST($9 AS TEXT) IS NULL OR (t.path IS NOT NULL AND t.path LIKE $9 ESCAPE '!'))
              AND (CAST($10 AS BIGINT) IS NULL OR t.id < $10)
             ORDER BY t.id DESC LIMIT $11"
        ))
        .bind(v.tenant_id)
        .bind(&vis)
        .bind(f.repository_id)
        .bind(&f.target_branch)
        .bind(&state_text)
        .bind(&f.severity)
        .bind(&f.category)
        .bind(&f.rule_id)
        .bind(&path_like)
        .bind(f.before)
        .bind(f.limit + 1)
        .fetch_all(self.pool())
        .await?;

        let decoded: Vec<TrackedFindingSummary> = rows
            .iter()
            .map(|r| decode_summary(r, now))
            .collect::<Result<_, _>>()?;
        let paged = page(decoded, f.limit, |item| item.id);
        Ok(TrackedFindingListResponse {
            items: paged.items,
            next_before: paged.next_before,
            counts,
        })
    }

    /// One tracked finding with its append-only observation history (oldest first), scoped by `v`.
    pub async fn tracked_finding(
        &self,
        v: Visibility<'_>,
        id: i64,
        now: i64,
    ) -> Result<Option<(TrackedFindingSummary, Vec<TrackedFindingObservation>)>, StorageError> {
        let row = sqlx::query(concat!(
            tracked_summary_select!(),
            visible!("r.id", "$2"),
            " AND t.id = $3"
        ))
        .bind(v.tenant_id)
        .bind(v.set())
        .bind(id)
        .fetch_optional(self.pool())
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let summary = decode_summary(&row, now)?;
        let obs_rows = sqlx::query(
            "SELECT id, kind, source_kind, change_id, change_number, run_id, finding_id,
                 finding_row_id, head_sha, merge_commit_sha, rule_version, outcome, reason, actor,
                 evidence_json, at
             FROM tracked_finding_observations
             WHERE tracked_finding_id = $1
             ORDER BY id",
        )
        .bind(id)
        .fetch_all(self.pool())
        .await?;
        let observations: Vec<TrackedFindingObservation> = obs_rows
            .iter()
            .map(decode_observation)
            .collect::<Result<_, _>>()?;
        Ok(Some((summary, observations)))
    }

    /// Records explicit risk acceptance on an open tracked finding, keeping `ACCEPTED_RISK`
    /// distinct from `RESOLVED` and `OBSOLETE`.
    pub async fn accept_tracked_finding_risk(
        &self,
        v: Visibility<'_>,
        id: i64,
        actor: &str,
        reason: &str,
        at: i64,
    ) -> Result<Option<TrackedFindingSummary>, StorageError> {
        let mut tx = self.write().await?;
        let row = sqlx::query(concat!(
            "SELECT t.state, t.repository_id FROM tracked_findings t
             JOIN repositories r ON r.id = t.repository_id
             WHERE t.tenant_id = $1 AND ",
            visible!("r.id", "$2"),
            " AND t.id = $3"
        ))
        .bind(v.tenant_id)
        .bind(v.set())
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let state: String = row.get(0);
        let repository_id: i64 = row.get(1);
        if state == "ACCEPTED_RISK" {
            let summary = fetch_summary_tx(&mut tx, v, id, at).await?;
            tx.commit().await?;
            return Ok(Some(summary));
        }

        if state != "OPEN" {
            return Err(StorageError::Conflict(format!(
                "tracked finding {id} is already {state} and cannot be marked ACCEPTED_RISK"
            )));
        }

        let updated = sqlx::query(
            "UPDATE tracked_findings
             SET state = 'ACCEPTED_RISK', accepted_by = $1, accepted_reason = $2, accepted_at = $3,
                 last_checked_at = $3, last_check_outcome = 'ACCEPTED_RISK',
                 last_check_reason = $2, proposed_fix_change_id = NULL,
                 proposed_fix_change_number = NULL, proposed_fix_run_id = NULL,
                 proposed_fix_basis = NULL, proposed_fix_at = NULL, updated_at = $3
             WHERE id = $4 AND state = 'OPEN'",
        )
        .bind(actor)
        .bind(reason)
        .bind(at)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() == 0 {
            return Err(StorageError::Conflict(format!(
                "tracked finding {id} changed state concurrently"
            )));
        }

        insert_observation(
            &mut tx,
            id,
            TrackedObservationKind::AcceptedRisk,
            TrackedSourceKind::RiskAcceptance,
            &format!("accept_risk:{at}:{actor}"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            TrackedCheckOutcome::AcceptedRisk,
            reason,
            Some(actor),
            &[],
            at,
        )
        .await?;
        Audit {
            tenant_id: v.tenant_id,
            actor,
            action: "TRACKED_FINDING_ACCEPTED_RISK",
            target: format!("tracked_finding:{id}"),
            repository_id: Some(repository_id),
            metadata: json!({"reason": reason}),
            at,
        }
        .record(&mut tx)
        .await?;
        let summary = fetch_summary_tx(&mut tx, v, id, at).await?;
        tx.commit().await?;
        Ok(Some(summary))
    }

    /// Marks a completed server run as lineage-applied once (used by project reviews reconciled
    /// against tracked findings).
    pub async fn mark_run_lineage_applied(&self, run_id: &str) -> Result<bool, StorageError> {
        let mut tx = self.write().await?;
        let updated = sqlx::query(
            "UPDATE runs SET lineage_applied = 1 WHERE id = $1 AND lineage_applied = 0",
        )
        .bind(run_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(updated.rows_affected() > 0)
    }
}
