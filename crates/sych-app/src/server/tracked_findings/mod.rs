//! Repository-level tracked-finding reconciliation (merged PRs, open PR provisional fixes, and
//! tracked-branch project reviews) (`#365`).

mod http;

use std::collections::BTreeSet;

use sych_core::project_history::RunCoverage;
use sych_core::publication::dismiss;
use sych_core::schedule::ScmState;
use sych_core::suggest::RuleVersions;
use sych_core::tracked_findings::{
    TrackedCheckOutcome, TrackedDecision, TrackedSourceKind, eligible_for_tracking,
    merged_revision_matches, reconcile_pr, reconcile_project_review,
};
use sych_core::{
    DiffManifest, FindingCategory, ReviewResult, RunFacts, RunId, Severity, SourceSnapshot,
    Timestamp,
};
use sych_storage::{ChangeRow, MergedTrackedInput, Partition, TrackedDecisionInput};

use super::engine::Engine;

pub use http::{accept_risk, detail, list};

fn category_name(c: FindingCategory) -> &'static str {
    match c {
        FindingCategory::Defect => "DEFECT",
        FindingCategory::RuleViolation => "RULE_VIOLATION",
        FindingCategory::Improvement => "IMPROVEMENT",
        FindingCategory::Nit => "NIT",
    }
}

fn severity_name(s: Severity) -> &'static str {
    match s {
        Severity::Info => "INFO",
        Severity::Low => "LOW",
        Severity::Medium => "MEDIUM",
        Severity::High => "HIGH",
        Severity::Critical => "CRITICAL",
    }
}

impl Engine {
    /// Hook called by `Engine::handle` when a change closes; reconciles tracked findings only
    /// when the pull request actually merged.
    pub(super) async fn on_merged_cancel(
        &self,
        change: &ChangeRow,
        state: &ScmState,
        now: Timestamp,
    ) -> anyhow::Result<()> {
        if state.merged {
            Box::pin(self.reconcile_merged_change(
                change,
                &state.head_sha,
                &state.base_ref,
                state.merge_commit_sha.as_deref(),
                state.merged_at,
                now,
            ))
            .await?;
        }

        Ok(())
    }

    /// Reconciles repository tracked findings when `change` merges into `target_branch`.
    ///
    /// Verifies that the latest completed review run actually reviewed `merged_head_sha`; an
    /// unreviewed merge revision neither creates debt nor resolves existing tracked findings.
    pub async fn reconcile_merged_change(
        &self,
        change: &ChangeRow,
        merged_head_sha: &str,
        target_branch: &str,
        merge_commit_sha: Option<&str>,
        merged_at: Option<i64>,
        now: Timestamp,
    ) -> anyhow::Result<usize> {
        self.lineage_once().await?;
        self.reconcile_merged_change_after_lineage(
            change,
            merged_head_sha,
            target_branch,
            merge_commit_sha,
            merged_at,
            now,
        )
        .await
    }

    pub(super) async fn reconcile_merged_change_after_lineage(
        &self,
        change: &ChangeRow,
        merged_head_sha: &str,
        target_branch: &str,
        merge_commit_sha: Option<&str>,
        merged_at: Option<i64>,
        now: Timestamp,
    ) -> anyhow::Result<usize> {
        let storage = &self.app.storage;

        let tenant = &change.partition.tenant_id;
        let Some((run_id, inputs)) = storage
            .latest_completed_review_run(tenant, change.id)
            .await?
        else {
            storage
                .log_event(
                    change.id,
                    None,
                    "TRACKED_SKIPPED",
                    "merged pull request has no completed review",
                    now,
                )
                .await?;
            return Ok(0);
        };

        let snapshot: Option<SourceSnapshot> = storage
            .load_artifact(tenant, run_id, "source_snapshot")
            .await
            .ok();
        let reviewed_head_owned = inputs
            .as_ref()
            .map(|i| i.head_sha.clone())
            .or_else(|| snapshot.as_ref().map(|s| s.head.to_string()));
        let Some(reviewed_head) = reviewed_head_owned
            .as_deref()
            .filter(|head| merged_revision_matches(head, merged_head_sha))
        else {
            storage
                .log_event(
                    change.id,
                    Some(&run_id.to_string()),
                    "TRACKED_SKIPPED",
                    "merged head revision does not match latest reviewed revision",
                    now,
                )
                .await?;
            return Ok(0);
        };

        let mut result = storage.load_result(tenant, run_id).await?;
        let dismissed = storage.dismissed_findings(change.id).await?;
        dismiss(&mut result, &dismissed);
        let manifest: DiffManifest = storage
            .load_artifact(tenant, run_id, "diff_manifest")
            .await?;
        let facts: RunFacts = storage
            .load_artifact(tenant, run_id, "facts")
            .await
            .unwrap_or_default();
        let versions: RuleVersions = storage
            .load_artifact(tenant, run_id, "rule_versions")
            .await
            .unwrap_or_default();
        let per_pr_rows = storage.findings_of(change.id).await?;
        let run_id_str = run_id.to_string();
        let seen_at = merged_at.unwrap_or_else(|| now.as_second());
        let change_number = i64::try_from(change.number).ok();

        let (eligible_fps, applied_new) = self
            .record_merged_open_findings(
                change,
                target_branch,
                &run_id_str,
                reviewed_head,
                merge_commit_sha,
                change_number,
                seen_at,
                &per_pr_rows,
                &result,
                &versions,
            )
            .await?;

        let applied_existing = self
            .reconcile_existing_on_merge(
                change,
                target_branch,
                &run_id_str,
                reviewed_head,
                merge_commit_sha,
                change_number,
                seen_at,
                &eligible_fps,
                &result,
                &manifest,
                &facts,
                &versions,
            )
            .await?;
        Ok(applied_new + applied_existing)
    }

    #[allow(clippy::too_many_arguments)] // internal handoff from reconcile_merged_change_after_lineage
    async fn reconcile_existing_on_merge(
        &self,
        change: &ChangeRow,
        target_branch: &str,
        run_id_str: &str,
        reviewed_head: &str,
        merge_commit_sha: Option<&str>,
        change_number: Option<i64>,
        seen_at: i64,
        eligible_fps: &BTreeSet<String>,
        result: &ReviewResult,
        manifest: &DiffManifest,
        facts: &RunFacts,
        versions: &RuleVersions,
    ) -> anyhow::Result<usize> {
        let storage = &self.app.storage;
        let open_priors: Vec<_> = storage
            .open_tracked_findings(&change.partition, change.repository_id, target_branch)
            .await?
            .into_iter()
            .filter(|p| !eligible_fps.contains(&p.fingerprint))
            .collect();
        if open_priors.is_empty() {
            return Ok(0);
        }

        let dedup_key = format!("merged_pr:{}:{run_id_str}", change.id);
        let decisions = reconcile_pr(&open_priors, result, manifest, facts, &versions.rules, true);
        let mut applied = 0usize;
        for (prior, (_, decision)) in open_priors.iter().zip(decisions) {
            let rule_version = prior
                .rule_id
                .as_ref()
                .and_then(|id| versions.rules.get(id))
                .copied()
                .map(i64::from);
            let updated = storage
                .apply_tracked_decision(&TrackedDecisionInput {
                    tracked_finding_id: prior.id,
                    source_kind: TrackedSourceKind::MergedPr,
                    dedup_key: &dedup_key,
                    change_id: Some(change.id),
                    change_number,
                    run_id: Some(run_id_str),
                    head_sha: Some(reviewed_head),
                    merge_commit_sha,
                    rule_version,
                    decision,
                    at: seen_at,
                })
                .await?;
            if updated {
                applied += 1;
            }
        }
        Ok(applied)
    }

    #[allow(clippy::too_many_arguments)] // internal handoff from reconcile_merged_change_after_lineage
    async fn record_merged_open_findings(
        &self,
        change: &ChangeRow,
        target_branch: &str,
        run_id_str: &str,
        reviewed_head: &str,
        merge_commit_sha: Option<&str>,
        change_number: Option<i64>,
        seen_at: i64,
        per_pr_rows: &[sych_storage::FindingRow],
        result: &ReviewResult,
        versions: &RuleVersions,
    ) -> anyhow::Result<(BTreeSet<String>, usize)> {
        let storage = &self.app.storage;
        let mut eligible_fps = BTreeSet::new();
        let mut applied = 0usize;

        for row in per_pr_rows.iter().filter(|r| r.state == "OPEN") {
            let Some(finding) = result
                .findings
                .iter()
                .find(|f| f.fingerprint.to_string() == row.fingerprint)
            else {
                continue;
            };
            if !eligible_for_tracking(finding, &row.state) {
                continue;
            }

            eligible_fps.insert(row.fingerprint.clone());
            let first = finding.anchors.first();
            let path = first.map(|a| a.path.as_str());
            let start_line = first.map(|a| i64::from(a.start_line));
            let end_line = first.map(|a| i64::from(a.end_line));
            let rule_version = finding
                .rule_id
                .as_ref()
                .and_then(|id| versions.rules.get(id))
                .copied()
                .map(i64::from);
            let evidence_ids: Vec<String> = finding
                .evidence_ids
                .iter()
                .map(ToString::to_string)
                .collect();
            let (_, fresh) = storage
                .upsert_merged_tracked_finding(&MergedTrackedInput {
                    partition: &change.partition,
                    repository_id: change.repository_id,
                    target_branch,
                    fingerprint: &row.fingerprint,
                    category: category_name(finding.category),
                    severity: severity_name(finding.severity),
                    title: &finding.title,
                    rule_id: finding.rule_id.as_deref(),
                    rule_version,
                    path,
                    start_line,
                    end_line,
                    change_id: change.id,
                    change_number,
                    run_id: run_id_str,
                    finding_id: &finding.id.to_string(),
                    finding_row_id: Some(row.id),
                    head_sha: reviewed_head,
                    merge_commit_sha,
                    evidence_ids: &evidence_ids,
                    seen_at,
                })
                .await?;
            if fresh {
                applied += 1;
            }
        }

        Ok((eligible_fps, applied))
    }

    /// Evaluates open tracked findings of the target branch against a completed review of an open
    /// PR: records provisional proposed fixes (never settling the repository record) and clears
    /// stale proposed fixes if the open PR later regresses.
    #[allow(clippy::too_many_arguments)] // internal handoff from lineage_once
    pub(super) async fn reconcile_open_pr_run(
        &self,
        change: &ChangeRow,
        run_id: &str,
        result: &ReviewResult,
        manifest: &DiffManifest,
        facts: &RunFacts,
        versions: &RuleVersions,
        at: i64,
    ) -> anyhow::Result<usize> {
        let storage = &self.app.storage;
        let latest = storage.latest(change.id).await?;
        let target_branch = change
            .base_ref
            .as_deref()
            .or_else(|| latest.as_ref().map(|l| l.inputs.base_ref.as_str()));
        let Some(target_branch) = target_branch else {
            return Ok(0);
        };

        let open_priors = storage
            .open_tracked_findings(&change.partition, change.repository_id, target_branch)
            .await?;
        if open_priors.is_empty() {
            return Ok(0);
        }

        let head_sha = latest
            .as_ref()
            .map(|l| l.inputs.head_sha.as_str())
            .or(change.head_sha.as_deref());
        let change_number = i64::try_from(change.number).ok();
        let dedup_key = format!("open_pr:{}:{run_id}", change.id);
        let decisions = reconcile_pr(
            &open_priors,
            result,
            manifest,
            facts,
            &versions.rules,
            false,
        );
        let mut applied = 0usize;
        for (prior, (_, decision)) in open_priors.iter().zip(decisions) {
            let record = match &decision {
                TrackedDecision::ProposedFix { .. } => true,
                TrackedDecision::StillOpen { outcome, .. } => {
                    *outcome != TrackedCheckOutcome::UnrelatedChange
                        && (*outcome == TrackedCheckOutcome::StillOpen
                            || prior.proposed_fix_change_id == Some(change.id))
                }
                TrackedDecision::Resolved { .. } | TrackedDecision::Obsolete { .. } => false,
            };
            if !record {
                continue;
            }

            let rule_version = prior
                .rule_id
                .as_ref()
                .and_then(|id| versions.rules.get(id))
                .copied()
                .map(i64::from);
            let updated = storage
                .apply_tracked_decision(&TrackedDecisionInput {
                    tracked_finding_id: prior.id,
                    source_kind: TrackedSourceKind::OpenPr,
                    dedup_key: &dedup_key,
                    change_id: Some(change.id),
                    change_number,
                    run_id: Some(run_id),
                    head_sha,
                    merge_commit_sha: None,
                    rule_version,
                    decision,
                    at,
                })
                .await?;
            if updated {
                applied += 1;
            }
        }

        Ok(applied)
    }

    /// Reconciles open tracked findings of `(repository_id, target_branch)` against a completed
    /// project review of that tracked branch.
    #[allow(clippy::too_many_arguments)] // explicit repository and branch coordinates
    pub async fn reconcile_project_review(
        &self,
        tenant_id: &str,
        repository_id: i64,
        access_scope: &str,
        target_branch: &str,
        run_id: RunId,
        fixture_paths: &[String],
        at: i64,
    ) -> anyhow::Result<usize> {
        let storage = &self.app.storage;
        let partition = Partition {
            tenant_id: tenant_id.to_owned(),
            access_scope: access_scope.to_owned(),
        };
        let open_priors = storage
            .open_tracked_findings(&partition, repository_id, target_branch)
            .await?;
        if open_priors.is_empty() {
            return Ok(0);
        }

        let result = storage.load_result(tenant_id, run_id).await?;
        let snapshot: Option<SourceSnapshot> = storage
            .load_artifact(tenant_id, run_id, "source_snapshot")
            .await
            .ok();
        let facts: Option<RunFacts> = storage.load_artifact(tenant_id, run_id, "facts").await.ok();
        let versions: RuleVersions = storage
            .load_artifact(tenant_id, run_id, "rule_versions")
            .await
            .unwrap_or_default();

        let paths: Option<Vec<String>> = snapshot
            .as_ref()
            .and_then(|s| s.project.as_ref().map(|p| p.paths.clone()))
            .or_else(|| result.project_history.as_ref().map(|h| h.paths.clone()))
            .or_else(|| result.project_review.as_ref().map(|_| Vec::new()));
        let coverage = RunCoverage {
            result: &result,
            paths: paths.as_deref(),
            fixture_paths,
            facts: facts.as_ref(),
        };
        let decisions = reconcile_project_review(&open_priors, &coverage, &versions.rules);

        let run_id_str = run_id.to_string();
        let dedup_key = format!("project:{run_id_str}");
        let head_sha = snapshot.as_ref().map(|s| s.head.to_string());
        let mut applied = 0usize;
        for (prior, (_, decision)) in open_priors.iter().zip(decisions) {
            let rule_version = prior
                .rule_id
                .as_ref()
                .and_then(|id| versions.rules.get(id))
                .copied()
                .map(i64::from);
            let updated = storage
                .apply_tracked_decision(&TrackedDecisionInput {
                    tracked_finding_id: prior.id,
                    source_kind: TrackedSourceKind::ProjectReview,
                    dedup_key: &dedup_key,
                    change_id: None,
                    change_number: None,
                    run_id: Some(&run_id_str),
                    head_sha: head_sha.as_deref(),
                    merge_commit_sha: None,
                    rule_version,
                    decision,
                    at,
                })
                .await?;
            if updated {
                applied += 1;
            }
        }

        Ok(applied)
    }
}
