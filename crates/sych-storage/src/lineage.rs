//! Finding lineage, lifecycle history, feedback and waivers. One
//! transaction applies a revision's lineage; history rows are only ever appended.

use std::collections::BTreeMap;

use serde_json::json;
use sqlx::{Any, Row, Transaction};
use sych_core::config::RuleException;
use sych_core::lineage::{Decision, Prior};
use sych_core::publication::{GONE_MARKER, Posted};
use sych_core::{FindingCategory, Lifecycle, ReviewResult, Severity, Timestamp};

use crate::audit::Audit;
use crate::{Storage, StorageError};

pub(crate) fn category(text: &str) -> FindingCategory {
    match text {
        "RULE_VIOLATION" => FindingCategory::RuleViolation,
        "IMPROVEMENT" => FindingCategory::Improvement,
        "NIT" => FindingCategory::Nit,
        _ => FindingCategory::Defect,
    }
}

fn name(c: FindingCategory) -> &'static str {
    match c {
        FindingCategory::Defect => "DEFECT",
        FindingCategory::RuleViolation => "RULE_VIOLATION",
        FindingCategory::Improvement => "IMPROVEMENT",
        FindingCategory::Nit => "NIT",
    }
}

fn severity(s: Severity) -> &'static str {
    match s {
        Severity::Info => "INFO",
        Severity::Low => "LOW",
        Severity::Medium => "MEDIUM",
        Severity::High => "HIGH",
        Severity::Critical => "CRITICAL",
    }
}

#[allow(clippy::too_many_arguments)] // one history row
async fn event(
    tx: &mut Transaction<'_, Any>,
    finding: i64,
    run: Option<&str>,
    from: Option<&str>,
    to: &str,
    reason: &str,
    actor: Option<&str>,
    evidence: &[String],
    at: i64,
) -> Result<(), StorageError> {
    sqlx::query(
        "INSERT INTO finding_events (finding_id, run_id, from_state, to_state, reason, actor,
             evidence, at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(finding)
    .bind(run)
    .bind(from)
    .bind(to)
    .bind(reason)
    .bind(actor)
    .bind(serde_json::to_string(evidence)?)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// One finding's lifecycle row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingRow {
    pub id: i64,
    pub fingerprint: String,
    pub state: String,
    pub predecessor_id: Option<i64>,
}

impl Storage {
    /// Open findings of a change, as lineage needs them.
    pub async fn open_findings(&self, change_id: i64) -> Result<Vec<Prior>, StorageError> {
        let rows = sqlx::query(
            "SELECT fingerprint, category, rule_id, path FROM findings
             WHERE change_id = $1 AND state = 'OPEN' ORDER BY id",
        )
        .bind(change_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .iter()
            .map(|r| Prior {
                fingerprint: r.get(0),
                category: category(&r.get::<String, _>(1)),
                rule_id: r.get(2),
                path: r.get(3),
            })
            .collect())
    }

    /// The change's delivered inline comments with the finding each was posted for, whatever
    /// its state now, and whether the body last delivered carries the "no longer reported" note.
    /// A comment whose finding lineage has not recorded yet is left for a later revision.
    pub async fn posted_inline(&self, change_id: i64) -> Result<Vec<Posted>, StorageError> {
        let rows = sqlx::query(
            "SELECT p.id, f.fingerprint, f.category, f.rule_id, f.path,
                 CAST(CASE WHEN f.state = 'DISMISSED' THEN 1 ELSE 0 END AS BIGINT),
                 CAST(CASE WHEN o.body LIKE '%' || $2 || '%' THEN 1 ELSE 0 END AS BIGINT)
             FROM publication_objects p
             JOIN findings f ON f.change_id = p.change_id AND f.fingerprint = p.fingerprint
             JOIN publication_operations o ON o.id = (SELECT max(id) FROM publication_operations
                 WHERE object_id = p.id AND state = 'DELIVERED')
             WHERE p.change_id = $1 AND p.kind = 'INLINE' AND p.remote_id IS NOT NULL
             ORDER BY p.id",
        )
        .bind(change_id)
        .bind(GONE_MARKER)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .iter()
            .map(|r| Posted {
                object_id: r.get(0),
                prior: Prior {
                    fingerprint: r.get(1),
                    category: category(&r.get::<String, _>(2)),
                    rule_id: r.get(3),
                    path: r.get(4),
                },
                dismissed: r.get::<i64, _>(5) != 0,
                noted: r.get::<i64, _>(6) != 0,
            })
            .collect())
    }

    /// Records a revision's findings, with the `versions` of their rules in the run's policy, and
    /// the decisions about earlier open ones, once per run.
    pub async fn apply_lineage(
        &self,
        change_id: i64,
        run_id: &str,
        result: &ReviewResult,
        versions: &BTreeMap<String, u32>,
        decisions: &[(String, Decision)],
        at: i64,
    ) -> Result<bool, StorageError> {
        let mut tx = self.write().await?;
        let fresh = sqlx::query(
            "UPDATE runs SET lineage_applied = 1 WHERE id = $1 AND lineage_applied = 0",
        )
        .bind(run_id)
        .execute(&mut *tx)
        .await?;
        if fresh.rows_affected() == 0 {
            return Ok(false);
        }

        record_findings(&mut tx, change_id, run_id, result, versions, at).await?;
        record_decisions(&mut tx, change_id, run_id, decisions, at).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Completed server runs whose lineage is not applied yet, oldest generation first.
    pub async fn lineage_pending(&self) -> Result<Vec<(i64, String, String)>, StorageError> {
        let rows = sqlx::query(
            "SELECT u.change_id, u.id, u.tenant_id FROM runs u JOIN changes c ON c.id = u.change_id
             WHERE u.state = 'COMPLETED' AND u.lineage_applied = 0 AND u.mode = 'REVIEW'
               AND c.repository_id IS NOT NULL
             ORDER BY u.change_id, u.generation",
        )
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect())
    }

    pub async fn findings_of(&self, change_id: i64) -> Result<Vec<FindingRow>, StorageError> {
        let rows = sqlx::query(
            "SELECT id, fingerprint, state, predecessor_id FROM findings WHERE change_id = $1 ORDER BY id",
        )
        .bind(change_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .iter()
            .map(|r| FindingRow {
                id: r.get(0),
                fingerprint: r.get(1),
                state: r.get(2),
                predecessor_id: r.get(3),
            })
            .collect())
    }

    /// `(to_state, reason, actor)` of a finding's history, oldest first.
    pub async fn finding_history(
        &self,
        finding: i64,
    ) -> Result<Vec<(String, String, Option<String>)>, StorageError> {
        let rows = sqlx::query(
            "SELECT to_state, reason, actor FROM finding_events WHERE finding_id = $1 ORDER BY id",
        )
        .bind(finding)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect())
    }

    /// Structured feedback by an actor the caller authorized. `FALSE_POSITIVE` and `WONT_FIX`
    /// dismiss the finding with that actor and rationale; the technical evidence is untouched.
    #[allow(clippy::too_many_arguments)] // one feedback record
    pub async fn record_feedback(
        &self,
        tenant_id: &str,
        finding: i64,
        actor: &str,
        judgement: &str,
        scope: &str,
        rationale: &str,
        at: i64,
    ) -> Result<(), StorageError> {
        let mut tx = self.write().await?;
        let row = sqlx::query(
            "SELECT f.change_id, f.state, (SELECT policy_snapshot_id FROM runs WHERE id = f.last_run_id),
                 c.repository_id
             FROM findings f JOIN changes c ON c.id = f.change_id WHERE f.id = $1 AND c.tenant_id = $2",
        )
        .bind(finding)
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StorageError::Conflict(format!("finding {finding} not found")))?;
        let (change_id, state, policy, repository_id): (i64, String, Option<String>, Option<i64>) =
            (row.get(0), row.get(1), row.get(2), row.get(3));
        sqlx::query(
            "INSERT INTO feedback (tenant_id, change_id, finding_id, actor, judgement, scope,
                 rationale, policy_snapshot_id, at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(tenant_id)
        .bind(change_id)
        .bind(finding)
        .bind(actor)
        .bind(judgement)
        .bind(scope)
        .bind(rationale)
        .bind(policy)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        if matches!(judgement, "FALSE_POSITIVE" | "WONT_FIX") && state == "OPEN" {
            sqlx::query("UPDATE findings SET state = 'DISMISSED', updated_at = $1 WHERE id = $2")
                .bind(at)
                .bind(finding)
                .execute(&mut *tx)
                .await?;
            let reason = format!("{judgement}: {rationale}");
            event(
                &mut tx,
                finding,
                None,
                Some("OPEN"),
                "DISMISSED",
                &reason,
                Some(actor),
                &[],
                at,
            )
            .await?;
        }

        Audit {
            tenant_id,
            actor,
            action: "FINDING_FEEDBACK",
            target: format!("finding:{finding}"),
            repository_id,
            metadata: json!({"judgement": judgement, "scope": scope}),
            at,
        }
        .record(&mut tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

/// A scoped waiver as the API records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaiverRecord {
    pub rule_id: String,
    pub exception: RuleException,
}

impl Storage {
    /// Records a waiver for the change's repository; the caller authorized the author.
    #[allow(clippy::too_many_arguments)] // one waiver record
    pub async fn add_waiver(
        &self,
        tenant_id: &str,
        change_id: i64,
        rule_id: &str,
        exception: &RuleException,
        policy_snapshot_id: Option<&str>,
        at: i64,
    ) -> Result<i64, StorageError> {
        let mut tx = self.write().await?;
        let row = sqlx::query(
            "INSERT INTO waivers (tenant_id, repository_id, rule_id, paths, reason, owner, author,
                 expires_at, until, policy_snapshot_id, created_at)
             SELECT $1, c.repository_id, $2, $3, $4, $5, $6, $7, $8, $9, $10 FROM changes c
             WHERE c.id = $11 AND c.tenant_id = $12 AND c.repository_id IS NOT NULL
             RETURNING id, repository_id",
        )
        .bind(tenant_id)
        .bind(rule_id)
        .bind(serde_json::to_string(&exception.paths)?)
        .bind(&exception.reason)
        .bind(&exception.owner)
        .bind(&exception.author)
        .bind(exception.expires_at.map(Timestamp::as_second))
        .bind(&exception.until)
        .bind(policy_snapshot_id)
        .bind(at)
        .bind(change_id)
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?;
        let row =
            row.ok_or_else(|| StorageError::Conflict(format!("change {change_id} not found")))?;
        let id: i64 = row.get(0);
        Audit {
            tenant_id,
            actor: &exception.author,
            action: "WAIVER_CREATED",
            target: format!("waiver:{id}"),
            repository_id: row.get(1),
            metadata: json!({"rule_id": rule_id, "paths": exception.paths}),
            at,
        }
        .record(&mut tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Waivers in force for the change's repository at `at`.
    pub async fn active_waivers(
        &self,
        change_id: i64,
        at: i64,
    ) -> Result<Vec<WaiverRecord>, StorageError> {
        let rows = sqlx::query(
            "SELECT w.rule_id, w.paths, w.reason, w.owner, w.author, w.expires_at, w.until
             FROM waivers w JOIN changes c ON c.repository_id = w.repository_id
                 AND c.tenant_id = w.tenant_id
             WHERE c.id = $1 AND w.revoked_at IS NULL AND (w.expires_at IS NULL OR w.expires_at > $2)
             ORDER BY w.id",
        )
        .bind(change_id)
        .bind(at)
        .fetch_all(self.pool())
        .await?;
        rows.iter()
            .map(|r| {
                Ok(WaiverRecord {
                    rule_id: r.get(0),
                    exception: RuleException {
                        paths: serde_json::from_str(&r.get::<String, _>(1))?,
                        reason: r.get(2),
                        owner: r.get(3),
                        author: r.get(4),
                        expires_at: r
                            .get::<Option<i64>, _>(5)
                            .and_then(|s| Timestamp::from_second(s).ok()),
                        until: r.get(6),
                    },
                })
            })
            .collect()
    }
}

impl Storage {
    /// The policy snapshot of the change's latest run that pinned one.
    pub async fn latest_policy(&self, change_id: i64) -> Result<Option<String>, StorageError> {
        Ok(sqlx::query_scalar(
            "SELECT policy_snapshot_id FROM runs WHERE change_id = $1 AND mode = 'REVIEW'
                 AND policy_snapshot_id IS NOT NULL ORDER BY generation DESC LIMIT 1",
        )
        .bind(change_id)
        .fetch_optional(self.pool())
        .await?
        .flatten())
    }
}

/// Every finding of the revision: new ones open with a `found` event, known ones are touched.
async fn record_findings(
    tx: &mut Transaction<'_, Any>,
    change_id: i64,
    run_id: &str,
    result: &ReviewResult,
    versions: &BTreeMap<String, u32>,
    at: i64,
) -> Result<(), StorageError> {
    for f in &result.findings {
        if f.lifecycle == Lifecycle::Dismissed {
            continue;
        }

        let first = f.anchors.first();
        let path = first.map(|a| a.path.as_str().to_owned());
        let start_line = first.map(|a| i64::from(a.start_line));
        let end_line = first.map(|a| i64::from(a.end_line));
        let version = (f.rule_id.as_ref())
            .and_then(|id| versions.get(id))
            .copied();
        // A run that found it again names the version still producing it.
        let inserted: Option<i64> = sqlx::query_scalar(
            "INSERT INTO findings (change_id, fingerprint, finding_id, category, rule_id, path,
                 state, first_run_id, last_run_id, updated_at, severity, title, start_line, end_line,
                 rule_version)
             VALUES ($1, $2, $3, $4, $5, $6, 'OPEN', $7, $8, $9, $11, $12, $13, $14, $15)
             ON CONFLICT (change_id, fingerprint) DO UPDATE SET last_run_id = excluded.last_run_id,
                 updated_at = excluded.updated_at, severity = excluded.severity,
                 title = excluded.title, start_line = excluded.start_line,
                 end_line = excluded.end_line,
                 rule_version = coalesce(excluded.rule_version, findings.rule_version)
             RETURNING CASE WHEN findings.first_run_id = $10 THEN findings.id END",
        )
        .bind(change_id)
        .bind(f.fingerprint.to_string())
        .bind(f.id.to_string())
        .bind(name(f.category))
        .bind(&f.rule_id)
        .bind(path)
        .bind(run_id)
        .bind(run_id)
        .bind(at)
        .bind(run_id)
        .bind(severity(f.severity))
        .bind(&f.title)
        .bind(start_line)
        .bind(end_line)
        .bind(version.map(i64::from))
        .fetch_one(&mut **tx)
        .await?;
        if let Some(id) = inserted {
            let evidence: Vec<String> = f.evidence_ids.iter().map(ToString::to_string).collect();
            event(
                tx,
                id,
                Some(run_id),
                None,
                "OPEN",
                "found",
                None,
                &evidence,
                at,
            )
            .await?;
        }
    }

    Ok(())
}

/// What the lineage decided about earlier open findings, with one event each.
async fn record_decisions(
    tx: &mut Transaction<'_, Any>,
    change_id: i64,
    run_id: &str,
    decisions: &[(String, Decision)],
    at: i64,
) -> Result<(), StorageError> {
    for (fingerprint, decision) in decisions {
        let (to, reason, evidence) = match decision {
            Decision::Matched => continue,
            Decision::Continued { successor } => {
                sqlx::query(
                    "UPDATE findings SET predecessor_id = (SELECT id FROM findings
                         WHERE change_id = $1 AND fingerprint = $2)
                     WHERE change_id = $1 AND fingerprint = $3",
                )
                .bind(change_id)
                .bind(fingerprint)
                .bind(successor)
                .execute(&mut **tx)
                .await?;
                (
                    "OBSOLETE",
                    format!("continued as {successor} after a rename or move"),
                    Vec::new(),
                )
            }
            Decision::Resolved { basis, evidence } => ("RESOLVED", basis.clone(), evidence.clone()),
            Decision::Obsolete { basis } => ("OBSOLETE", basis.clone(), Vec::new()),
            // Still open: the history notes why it was not closed.
            Decision::Open { reason } => ("OPEN", reason.clone(), Vec::new()),
        };
        let id: Option<i64> = sqlx::query_scalar(
            "UPDATE findings SET state = $1, last_run_id = $2, updated_at = $3
             WHERE change_id = $4 AND fingerprint = $5 AND state = 'OPEN' RETURNING id",
        )
        .bind(to)
        .bind(run_id)
        .bind(at)
        .bind(change_id)
        .bind(fingerprint)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some(id) = id {
            event(
                tx,
                id,
                Some(run_id),
                Some("OPEN"),
                to,
                &reason,
                None,
                &evidence,
                at,
            )
            .await?;
        }
    }
    Ok(())
}
