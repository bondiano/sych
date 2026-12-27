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

        let change_info = storage.change(change_id).await.ok();
        let host = change_info
            .as_ref()
            .and_then(|c| self.conns.get(&c.connection_id))
            .map_or("github.com", |c| c.binding.provider_instance.as_str());
        let published = storage
            .published_comments_of_change(change_id)
            .await
            .unwrap_or_default();
        let (inline_comments, summary_comment) = index_published_comments(&published);

        let completed_runs = storage
            .completed_runs_of_change(change_id)
            .await
            .unwrap_or_default();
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
        if results.is_empty()
            && let Ok(Some(latest)) = storage.latest_completed_result(tenant, change_id).await
        {
            results.push(latest);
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

            let fp_str = f.fingerprint.to_string();
            if !seen_fingerprints.insert(fp_str.clone()) {
                continue;
            }

            let Some(first) = f.anchors.first() else {
                continue;
            };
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
