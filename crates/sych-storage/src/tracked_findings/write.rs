//! Write-side persistence for repository-level tracked findings (`#365`): idempotent merge
//! upserts, append-only observations, and single-settlement reconciliation updates.

use sqlx::{Any, Row, Transaction};
use sych_core::tracked_findings::{
    TrackedCheckOutcome, TrackedDecision, TrackedFindingState, TrackedObservationKind,
    TrackedSourceKind,
};

use super::{MergedTrackedInput, TrackedDecisionInput};
use crate::{Storage, StorageError};

#[allow(clippy::too_many_arguments)] // one observation row
pub(super) async fn insert_observation(
    tx: &mut Transaction<'_, Any>,
    tracked_finding_id: i64,
    kind: TrackedObservationKind,
    source_kind: TrackedSourceKind,
    dedup_key: &str,
    change_id: Option<i64>,
    change_number: Option<i64>,
    run_id: Option<&str>,
    finding_id: Option<&str>,
    finding_row_id: Option<i64>,
    head_sha: Option<&str>,
    merge_commit_sha: Option<&str>,
    rule_version: Option<i64>,
    outcome: TrackedCheckOutcome,
    reason: &str,
    actor: Option<&str>,
    evidence: &[String],
    at: i64,
) -> Result<bool, StorageError> {
    let inserted: Option<i64> = sqlx::query_scalar(
        "INSERT INTO tracked_finding_observations (
             tracked_finding_id, kind, source_kind, dedup_key, change_id, change_number, run_id,
             finding_id, finding_row_id, head_sha, merge_commit_sha, rule_version, outcome,
             reason, actor, evidence_json, at
         ) VALUES (
             $1, $2, $3, $4, $5, $6, $7,
             $8, $9, $10, $11, $12, $13,
             $14, $15, $16, $17
         )
         ON CONFLICT (tracked_finding_id, dedup_key) DO NOTHING
         RETURNING id",
    )
    .bind(tracked_finding_id)
    .bind(kind.as_str())
    .bind(source_kind.as_str())
    .bind(dedup_key)
    .bind(change_id)
    .bind(change_number)
    .bind(run_id)
    .bind(finding_id)
    .bind(finding_row_id)
    .bind(head_sha)
    .bind(merge_commit_sha)
    .bind(rule_version)
    .bind(outcome.as_str())
    .bind(reason)
    .bind(actor)
    .bind(serde_json::to_string(evidence)?)
    .bind(at)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(inserted.is_some())
}

async fn reobserve_existing_merged(
    tx: &mut Transaction<'_, Any>,
    input: &MergedTrackedInput<'_>,
    dedup_key: &str,
) -> Result<(i64, bool), StorageError> {
    let existing = sqlx::query(
        "SELECT id, state, proposed_fix_change_id FROM tracked_findings
         WHERE tenant_id = $1 AND repository_id = $2 AND access_scope = $3
           AND target_branch = $4 AND fingerprint = $5",
    )
    .bind(&input.partition.tenant_id)
    .bind(input.repository_id)
    .bind(&input.partition.access_scope)
    .bind(input.target_branch)
    .bind(input.fingerprint)
    .fetch_one(&mut **tx)
    .await?;
    let id: i64 = existing.get(0);
    let state: String = existing.get(1);
    let proposed_change: Option<i64> = existing.get(2);

    let recorded = insert_observation(
        tx,
        id,
        TrackedObservationKind::ReobservedMerged,
        TrackedSourceKind::MergedPr,
        dedup_key,
        Some(input.change_id),
        input.change_number,
        Some(input.run_id),
        Some(input.finding_id),
        input.finding_row_id,
        Some(input.head_sha),
        input.merge_commit_sha,
        input.rule_version,
        TrackedCheckOutcome::StillOpen,
        "same open defect observed on another merged pull request",
        None,
        input.evidence_ids,
        input.seen_at,
    )
    .await?;

    if recorded && state == "OPEN" {
        let sql = if proposed_change == Some(input.change_id) {
            "UPDATE tracked_findings
             SET last_checked_at = $1, last_checked_run_id = $2,
                 last_checked_change_id = $3, last_checked_change_number = $4,
                 last_check_outcome = 'STILL_OPEN',
                 last_check_reason = 'same open defect observed on another merged pull request',
                 proposed_fix_change_id = NULL, proposed_fix_change_number = NULL,
                 proposed_fix_run_id = NULL, proposed_fix_basis = NULL,
                 proposed_fix_at = NULL, updated_at = $1
             WHERE id = $5 AND state = 'OPEN'"
        } else {
            "UPDATE tracked_findings
             SET last_checked_at = $1, last_checked_run_id = $2,
                 last_checked_change_id = $3, last_checked_change_number = $4,
                 last_check_outcome = 'STILL_OPEN',
                 last_check_reason = 'same open defect observed on another merged pull request',
                 updated_at = $1
             WHERE id = $5 AND state = 'OPEN'"
        };
        sqlx::query(sql)
            .bind(input.seen_at)
            .bind(input.run_id)
            .bind(input.change_id)
            .bind(input.change_number)
            .bind(id)
            .execute(&mut **tx)
            .await?;
    }

    Ok((id, recorded))
}

async fn settle_tracked(
    tx: &mut Transaction<'_, Any>,
    input: &TrackedDecisionInput<'_>,
    state: TrackedFindingState,
    kind: TrackedObservationKind,
    outcome: TrackedCheckOutcome,
    basis: &str,
    evidence: &[String],
) -> Result<bool, StorageError> {
    let updated = sqlx::query(
        "UPDATE tracked_findings
         SET state = $1, resolved_change_id = $2, resolved_change_number = $3,
             resolved_run_id = $4, resolved_head_sha = $5,
             resolved_merge_commit_sha = $6, resolved_basis = $7,
             resolved_evidence_json = $8, resolved_at = $9,
             last_checked_at = $9, last_checked_run_id = $4,
             last_checked_change_id = $2, last_checked_change_number = $3,
             last_check_outcome = $10, last_check_reason = $7,
             proposed_fix_change_id = NULL, proposed_fix_change_number = NULL,
             proposed_fix_run_id = NULL, proposed_fix_basis = NULL,
             proposed_fix_at = NULL, updated_at = $9
         WHERE id = $11 AND state = 'OPEN'",
    )
    .bind(state.as_str())
    .bind(input.change_id)
    .bind(input.change_number)
    .bind(input.run_id)
    .bind(input.head_sha)
    .bind(input.merge_commit_sha)
    .bind(basis)
    .bind(serde_json::to_string(evidence)?)
    .bind(input.at)
    .bind(outcome.as_str())
    .bind(input.tracked_finding_id)
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() == 0 {
        return Ok(false);
    }

    insert_observation(
        tx,
        input.tracked_finding_id,
        kind,
        input.source_kind,
        input.dedup_key,
        input.change_id,
        input.change_number,
        input.run_id,
        None,
        None,
        input.head_sha,
        input.merge_commit_sha,
        input.rule_version,
        outcome,
        basis,
        None,
        evidence,
        input.at,
    )
    .await?;
    Ok(true)
}

async fn record_proposed_fix(
    tx: &mut Transaction<'_, Any>,
    input: &TrackedDecisionInput<'_>,
    basis: &str,
    evidence: &[String],
) -> Result<bool, StorageError> {
    let recorded = insert_observation(
        tx,
        input.tracked_finding_id,
        TrackedObservationKind::ProposedFix,
        input.source_kind,
        input.dedup_key,
        input.change_id,
        input.change_number,
        input.run_id,
        None,
        None,
        input.head_sha,
        input.merge_commit_sha,
        input.rule_version,
        TrackedCheckOutcome::ProposedFix,
        basis,
        None,
        evidence,
        input.at,
    )
    .await?;
    if !recorded {
        return Ok(false);
    }

    sqlx::query(
        "UPDATE tracked_findings
         SET proposed_fix_change_id = $1, proposed_fix_change_number = $2,
             proposed_fix_run_id = $3, proposed_fix_basis = $4, proposed_fix_at = $5,
             last_checked_at = $5, last_checked_run_id = $3,
             last_checked_change_id = $1, last_checked_change_number = $2,
             last_check_outcome = 'PROPOSED_FIX', last_check_reason = $4,
             updated_at = $5
         WHERE id = $6 AND state = 'OPEN'",
    )
    .bind(input.change_id)
    .bind(input.change_number)
    .bind(input.run_id)
    .bind(basis)
    .bind(input.at)
    .bind(input.tracked_finding_id)
    .execute(&mut **tx)
    .await?;
    Ok(true)
}

async fn record_still_open(
    tx: &mut Transaction<'_, Any>,
    input: &TrackedDecisionInput<'_>,
    proposed_change: Option<i64>,
    outcome: TrackedCheckOutcome,
    reason: &str,
) -> Result<bool, StorageError> {
    let recorded = insert_observation(
        tx,
        input.tracked_finding_id,
        TrackedObservationKind::CheckedOpen,
        input.source_kind,
        input.dedup_key,
        input.change_id,
        input.change_number,
        input.run_id,
        None,
        None,
        input.head_sha,
        input.merge_commit_sha,
        input.rule_version,
        outcome,
        reason,
        None,
        &[],
        input.at,
    )
    .await?;
    if !recorded {
        return Ok(false);
    }

    let sql = if input.change_id.is_some() && proposed_change == input.change_id {
        "UPDATE tracked_findings
         SET last_checked_at = $1, last_checked_run_id = $2,
             last_checked_change_id = $3, last_checked_change_number = $4,
             last_check_outcome = $5, last_check_reason = $6,
             proposed_fix_change_id = NULL, proposed_fix_change_number = NULL,
             proposed_fix_run_id = NULL, proposed_fix_basis = NULL,
             proposed_fix_at = NULL, updated_at = $1
         WHERE id = $7 AND state = 'OPEN'"
    } else {
        "UPDATE tracked_findings
         SET last_checked_at = $1, last_checked_run_id = $2,
             last_checked_change_id = $3, last_checked_change_number = $4,
             last_check_outcome = $5, last_check_reason = $6, updated_at = $1
         WHERE id = $7 AND state = 'OPEN'"
    };
    sqlx::query(sql)
        .bind(input.at)
        .bind(input.run_id)
        .bind(input.change_id)
        .bind(input.change_number)
        .bind(outcome.as_str())
        .bind(reason)
        .bind(input.tracked_finding_id)
        .execute(&mut **tx)
        .await?;
    Ok(true)
}

impl Storage {
    /// Upserts a repository tracked finding for an open confirmed defect or rule violation carried
    /// by a merged PR. Duplicate webhook deliveries for the same `(change_id, run_id)` are no-ops;
    /// a second merged PR with the same fingerprint on the same repository, access scope, and
    /// target branch keeps a single record and appends a `REOBSERVED_MERGED` observation.
    pub async fn upsert_merged_tracked_finding(
        &self,
        input: &MergedTrackedInput<'_>,
    ) -> Result<(i64, bool), StorageError> {
        let evidence_json = serde_json::to_string(input.evidence_ids)?;
        let dedup_key = format!("merged_pr:{}:{}", input.change_id, input.run_id);
        let mut tx = self.write().await?;
        let inserted: Option<i64> = sqlx::query_scalar(
            "INSERT INTO tracked_findings (
                 tenant_id, repository_id, access_scope, target_branch, fingerprint, state,
                 category, severity, title, rule_id, rule_version, path, start_line, end_line,
                 first_change_id, first_change_number, first_run_id, first_finding_id,
                 first_finding_row_id, first_head_sha, first_merge_commit_sha,
                 first_evidence_json, first_seen_at, last_checked_at, last_checked_run_id,
                 last_checked_change_id, last_checked_change_number, last_check_outcome,
                 last_check_reason, resolved_evidence_json, updated_at
             ) VALUES (
                 $1, $2, $3, $4, $5, 'OPEN',
                 $6, $7, $8, $9, $10, $11, $12, $13,
                 $14, $15, $16, $17,
                 $18, $19, $20,
                 $21, $22, $22, $16,
                 $14, $15, 'CONFIRMED',
                 'merged with open defect', '[]', $22
             )
             ON CONFLICT (tenant_id, repository_id, access_scope, target_branch, fingerprint)
             DO NOTHING
             RETURNING id",
        )
        .bind(&input.partition.tenant_id)
        .bind(input.repository_id)
        .bind(&input.partition.access_scope)
        .bind(input.target_branch)
        .bind(input.fingerprint)
        .bind(input.category)
        .bind(input.severity)
        .bind(input.title)
        .bind(input.rule_id)
        .bind(input.rule_version)
        .bind(input.path)
        .bind(input.start_line)
        .bind(input.end_line)
        .bind(input.change_id)
        .bind(input.change_number)
        .bind(input.run_id)
        .bind(input.finding_id)
        .bind(input.finding_row_id)
        .bind(input.head_sha)
        .bind(input.merge_commit_sha)
        .bind(&evidence_json)
        .bind(input.seen_at)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(id) = inserted {
            let recorded = insert_observation(
                &mut tx,
                id,
                TrackedObservationKind::MergedOpen,
                TrackedSourceKind::MergedPr,
                &dedup_key,
                Some(input.change_id),
                input.change_number,
                Some(input.run_id),
                Some(input.finding_id),
                input.finding_row_id,
                Some(input.head_sha),
                input.merge_commit_sha,
                input.rule_version,
                TrackedCheckOutcome::Confirmed,
                "merged with open defect",
                None,
                input.evidence_ids,
                input.seen_at,
            )
            .await?;
            tx.commit().await?;
            return Ok((id, recorded));
        }

        let (id, recorded) = reobserve_existing_merged(&mut tx, input, &dedup_key).await?;
        tx.commit().await?;
        Ok((id, recorded))
    }

    /// Applies one reconciliation decision to an `OPEN` tracked finding. Settlement (`RESOLVED` /
    /// `OBSOLETE`) is guarded atomically by `WHERE state = 'OPEN'` so concurrent deliveries close
    /// the record at most once.
    pub async fn apply_tracked_decision(
        &self,
        input: &TrackedDecisionInput<'_>,
    ) -> Result<bool, StorageError> {
        let mut tx = self.write().await?;
        let row =
            sqlx::query("SELECT state, proposed_fix_change_id FROM tracked_findings WHERE id = $1")
                .bind(input.tracked_finding_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let state: String = row.get(0);
        if state != "OPEN" {
            return Ok(false);
        }

        let proposed_change: Option<i64> = row.get(1);
        let applied = match &input.decision {
            TrackedDecision::Resolved { basis, evidence } => {
                settle_tracked(
                    &mut tx,
                    input,
                    TrackedFindingState::Resolved,
                    TrackedObservationKind::Resolved,
                    TrackedCheckOutcome::Resolved,
                    basis,
                    evidence,
                )
                .await?
            }
            TrackedDecision::Obsolete { basis } => {
                settle_tracked(
                    &mut tx,
                    input,
                    TrackedFindingState::Obsolete,
                    TrackedObservationKind::Obsolete,
                    TrackedCheckOutcome::Obsolete,
                    basis,
                    &[],
                )
                .await?
            }
            TrackedDecision::ProposedFix { basis, evidence } => {
                record_proposed_fix(&mut tx, input, basis, evidence).await?
            }
            TrackedDecision::StillOpen { outcome, reason } => {
                record_still_open(&mut tx, input, proposed_change, *outcome, reason).await?
            }
        };
        if applied {
            tx.commit().await?;
        }

        Ok(applied)
    }
}
