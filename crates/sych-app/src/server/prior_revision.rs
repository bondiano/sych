//! What a review of a change remembers: Sych's confirmed findings from earlier completed
//! revisions of the change (with trusted run/revision/comment provenance for `#364`), the
//! change's own dismissals, and the repository's recent false positives on other merged changes.
//! All of it is prompt data checked against HEAD; only the change's own dismissals ever suppress
//! a finding (`publication::dismiss`, which reads them on its own).

use std::collections::{BTreeMap, BTreeSet};

use sych_core::analysis::{DismissedFindingSummary, PriorFindingSummary, PriorRevisionContext};
use sych_core::publication::{DismissedFinding, matches_dismissed};
use sych_core::{Lifecycle, ReviewResult};
use sych_storage::{ObjectKind, PublishedCommentRef};

use super::engine::Engine;

/// How far back another merged change's false-positive dismissal is remembered.
const REPOSITORY_DISMISSAL_DAYS: i64 = 30;
/// Newest dismissals read per review; the prompt keeps only those on a unit's files.
const REPOSITORY_DISMISSAL_ROWS: i64 = 500;
/// Maximum earlier completed revisions of this PR scanned for prior suggestions.
const MAX_PRIOR_REVISIONS: usize = 5;

fn summary(d: &DismissedFinding) -> DismissedFindingSummary {
    DismissedFindingSummary {
        category: d.category,
        rule_id: d.rule_id.clone(),
        path: d.path.clone(),
        start_line: d.start_line,
        end_line: d.end_line,
        title: d
            .title
            .clone()
            .or_else(|| d.rule_id.clone())
            .unwrap_or_else(|| d.fingerprint.clone()),
        rationale: d.rationale.clone(),
    }
}

fn comment_url(
    host: &str,
    full_name: &str,
    number: u64,
    kind: ObjectKind,
    remote_id: &str,
) -> Option<String> {
    if number == 0 || full_name.is_empty() || remote_id.is_empty() {
        return None;
    }

    let base = host.trim_end_matches('/');
    let scheme = if base.starts_with("https://") || base.starts_with("http://") {
        base.to_owned()
    } else {
        format!("https://{base}")
    };
    match kind {
        ObjectKind::Inline => Some(format!(
            "{scheme}/{full_name}/pull/{number}#discussion_r{remote_id}"
        )),
        ObjectKind::Summary => Some(format!(
            "{scheme}/{full_name}/pull/{number}#issuecomment-{remote_id}"
        )),
        ObjectKind::Check => None,
    }
}

impl Engine {
    /// The prior-revision context of a review of `change_id`.
    pub async fn prior_revision(
        &self,
        tenant: &str,
        change_id: i64,
    ) -> anyhow::Result<PriorRevisionContext> {
        let storage = &self.app.storage;
        let dismissed = storage.dismissed_findings(change_id).await?;
        let since = (self.now)().as_second() - REPOSITORY_DISMISSAL_DAYS * 86_400;
        let repository_dismissals = storage
            .repository_dismissals(change_id, since, REPOSITORY_DISMISSAL_ROWS)
            .await?
            .iter()
            .map(summary)
            .collect();

        let change_info = match storage.change(change_id).await {
            Ok(info) => Some(info),
            Err(err) => {
                tracing::warn!(
                    change = change_id,
                    %err,
                    "change metadata unreadable; continuing without prior comment URLs"
                );
                None
            }
        };
        let host = change_info
            .as_ref()
            .and_then(|c| self.conns.get(&c.connection_id))
            .map_or("github.com", |c| c.binding.provider_instance.as_str());
        let published = match storage.published_comments_of_change(change_id).await {
            Ok(rows) => rows,
            Err(err) => {
                tracing::warn!(
                    change = change_id,
                    %err,
                    "published comments unreadable; continuing without prior comment references"
                );
                Vec::new()
            }
        };
        let (inline_comments, summary_comment) = index_published_comments(&published);

        let completed_runs = match storage.completed_runs_of_change(change_id).await {
            Ok(runs) => runs,
            Err(err) => {
                tracing::warn!(
                    change = change_id,
                    %err,
                    "completed runs unreadable; falling back to latest completed result"
                );
                Vec::new()
            }
        };
        let mut results: Vec<ReviewResult> = Vec::new();
        for run_id in completed_runs.into_iter().take(MAX_PRIOR_REVISIONS) {
            match storage.load_result(tenant, run_id).await {
                Ok(res) => results.push(res),
                Err(err) => {
                    tracing::warn!(
                        change = change_id,
                        %run_id,
                        %err,
                        "prior completed result unreadable; skipping"
                    );
                }
            }
        }
        if results.is_empty() {
            match storage.latest_completed_result(tenant, change_id).await {
                Ok(Some(latest)) => results.push(latest),
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(
                        change = change_id,
                        %err,
                        "latest completed result unreadable; continuing without prior findings"
                    );
                }
            }
        }

        let prior_findings = collect_prior_findings(
            results,
            &dismissed,
            &inline_comments,
            summary_comment.as_deref(),
            change_info
                .as_ref()
                .map(|c| (host, c.full_name.as_str(), c.number)),
        );

        Ok(PriorRevisionContext {
            prior_findings,
            dismissed_findings: dismissed.iter().map(summary).collect(),
            repository_dismissals,
        })
    }
}

fn collect_prior_findings(
    results: Vec<ReviewResult>,
    dismissed: &[DismissedFinding],
    inline_comments: &BTreeMap<String, String>,
    summary_comment: Option<&str>,
    pr_meta: Option<(&str, &str, u64)>,
) -> Vec<PriorFindingSummary> {
    let mut seen_fingerprints = BTreeSet::new();
    let mut prior_findings = Vec::new();
    for res in results {
        for f in res.findings {
            if f.lifecycle == Lifecycle::Dismissed
                || dismissed.iter().any(|d| matches_dismissed(&f, d))
            {
                continue;
            }

            let Some(first) = f.anchors.first() else {
                continue;
            };
            let fp_str = f.fingerprint.to_string();
            if !seen_fingerprints.insert(fp_str.clone()) {
                continue;
            }

            let (comment_kind, comment_id) = match inline_comments.get(&fp_str) {
                Some(id) => (Some(ObjectKind::Inline), Some(id.clone())),
                None => match summary_comment {
                    Some(id) => (Some(ObjectKind::Summary), Some(id.to_owned())),
                    None => (None, None),
                },
            };
            let url = match (pr_meta, comment_kind, comment_id.as_deref()) {
                (Some((host, full_name, number)), Some(kind), Some(cid)) => {
                    comment_url(host, full_name, number, kind, cid)
                }
                _ => None,
            };
            let short_fp = &f.fingerprint.hex()[..8.min(f.fingerprint.hex().len())];
            prior_findings.push(PriorFindingSummary {
                suggestion_id: Some(format!("rev{}-{short_fp}", res.review_revision)),
                finding_id: Some(f.id),
                run_id: Some(res.run_id),
                review_revision: Some(res.review_revision),
                fingerprint: Some(f.fingerprint),
                comment_id,
                comment_url: url,
                category: f.category,
                rule_id: f.rule_id,
                path: first.path.as_str().to_owned(),
                start_line: Some(first.start_line),
                end_line: Some(first.end_line),
                title: f.title,
                suggested_action: f.suggested_action,
            });
        }
    }
    prior_findings
}

fn index_published_comments(
    published: &[PublishedCommentRef],
) -> (BTreeMap<String, String>, Option<String>) {
    let mut inline = BTreeMap::new();
    let mut summary = None;
    for item in published {
        match item.kind {
            ObjectKind::Inline => {
                if let Some(fp) = &item.fingerprint {
                    inline
                        .entry(fp.clone())
                        .or_insert_with(|| item.remote_id.clone());
                }
            }
            ObjectKind::Summary if summary.is_none() => {
                summary = Some(item.remote_id.clone());
            }
            ObjectKind::Summary | ObjectKind::Check => {}
        }
    }
    (inline, summary)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use sych_core::{
        CodeRef, Coverage, EvidenceId, EvidenceManifestId, ExecutionOutcome, Finding,
        FindingCategory, FindingId, GitHashAlgorithm, GitObjectId, Lifecycle, PolicySnapshotId,
        Provenance, Recommendation, RepoPath, ResultId, ReviewLanguage, ReviewResult, RunId,
        SchemaVersion, ScopeManifest, Severity, SourceSide, SourceSnapshotId, Support, Timestamp,
        UsageSummary, sha256,
    };
    use sych_storage::ObjectKind;

    use super::{collect_prior_findings, comment_url, index_published_comments};

    fn make_result(revision: u64, anchors: Vec<CodeRef>) -> ReviewResult {
        ReviewResult {
            schema_version: SchemaVersion,
            result_id: ResultId::new_v7(),
            run_id: RunId::new_v7(),
            review_revision: revision,
            parent_result_id: None,
            source_snapshot_id: SourceSnapshotId(sha256(b"snap")),
            policy_snapshot_id: PolicySnapshotId(sha256(b"policy")),
            evidence_manifest_id: EvidenceManifestId::new_v7(),
            scope_manifest: ScopeManifest {
                revision: 1,
                units: Vec::new(),
                required_obligation_ids: Vec::new(),
                requested_profiles: Vec::new(),
                excluded: Vec::new(),
            },
            execution_outcome: ExecutionOutcome::PlanExecuted,
            coverage: Coverage::CompleteForScope,
            recommendation: Recommendation::AttentionRequired,
            findings: vec![Finding {
                id: FindingId::new_v7(),
                category: FindingCategory::Defect,
                severity: Severity::Medium,
                title: format!("finding rev {revision}"),
                explanation: "expl".into(),
                triggering_conditions: Vec::new(),
                consequence: "conseq".into(),
                anchors,
                evidence_ids: vec![EvidenceId::new_v7()],
                support: Support::StaticTrace,
                rule_id: None,
                obligation_ids: Vec::new(),
                suggested_action: "fix".into(),
                validation_expectation: "test".into(),
                fingerprint: sha256(b"same-fp"),
                predecessor_finding_id: None,
                lifecycle: Lifecycle::Open,
                scope: "unit".into(),
                limitations: Vec::new(),
                suggested_change: None,
                also: Vec::new(),
                proposed_by: Vec::new(),
                invariant: None,
                kept_check: None,
                revision_link: None,
            }],
            obligations: Vec::new(),
            unresolved_questions: Vec::new(),
            excluded_or_unreviewed: Vec::new(),
            rejected_candidates: Vec::new(),
            unresolved_candidates: Vec::new(),
            blocked_by: Vec::new(),
            usage_summary: UsageSummary::default(),
            created_at: Timestamp::now(),
            provenance: Provenance {
                engine_version: "test".into(),
                model_adapters: Vec::new(),
            },
            language: ReviewLanguage::En,
            target: None,
            routing: None,
            project_history: None,
            project_review: None,
            kept_check_results: Vec::new(),
            requirements_check: None,
            revision_continuity: None,
        }
    }

    #[test]
    fn anchorless_newer_occurrence_does_not_shadow_anchored_older_occurrence() {
        let newer_anchorless = make_result(2, Vec::new());
        let older_anchored = make_result(
            1,
            vec![CodeRef {
                snapshot_id: SourceSnapshotId(sha256(b"snap")),
                path: "src/sync.rs".parse::<RepoPath>().expect("path"),
                side: SourceSide::Head,
                blob_oid: GitObjectId::new(GitHashAlgorithm::Sha1, &"1".repeat(40)).expect("oid"),
                start_line: 10,
                end_line: 12,
                content_sha256: sha256(b"line"),
            }],
        );
        let prior = collect_prior_findings(
            vec![newer_anchorless, older_anchored],
            &[],
            &BTreeMap::new(),
            Some("42"),
            Some(("github.com", "acme/repo", 7)),
        );
        assert_eq!(prior.len(), 1);
        assert_eq!(prior[0].review_revision, Some(1));
        assert_eq!(
            prior[0].comment_url.as_deref(),
            Some("https://github.com/acme/repo/pull/7#issuecomment-42")
        );
    }

    #[test]
    fn index_and_url_handle_empty_or_check_comments() {
        assert_eq!(
            comment_url("github.com", "acme/repo", 1, ObjectKind::Check, "9"),
            None
        );
        let (inline, summary) = index_published_comments(&[]);
        assert!(inline.is_empty());
        assert!(summary.is_none());
    }
}
