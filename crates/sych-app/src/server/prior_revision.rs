//! What a review of a change remembers: Sych's open findings of the change's previous completed
//! revision, the change's own dismissals, and the repository's recent false positives on other
//! merged changes. All of it is prompt data checked against HEAD; only the change's own
//! dismissals ever suppress a finding (`publication::dismiss`, which reads them on its own).

use sych_core::Lifecycle;
use sych_core::analysis::{DismissedFindingSummary, PriorFindingSummary, PriorRevisionContext};
use sych_core::publication::{DismissedFinding, matches_dismissed};

use super::engine::Engine;

/// How far back another merged change's false-positive dismissal is remembered.
const REPOSITORY_DISMISSAL_DAYS: i64 = 30;
/// Newest dismissals read per review; the prompt keeps only those on a unit's files.
const REPOSITORY_DISMISSAL_ROWS: i64 = 500;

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
        let latest = match storage.latest_completed_result(tenant, change_id).await {
            Ok(result) => result,
            Err(err) => {
                tracing::warn!(change = change_id, %err, "latest completed result unreadable; continuing without prior findings");
                None
            }
        };
        let prior_findings = latest
            .into_iter()
            .flat_map(|r| r.findings)
            .filter(|f| {
                f.lifecycle == Lifecycle::Open && !dismissed.iter().any(|d| matches_dismissed(f, d))
            })
            .filter_map(|f| {
                let first = f.anchors.first()?;
                Some(PriorFindingSummary {
                    category: f.category,
                    rule_id: f.rule_id,
                    path: first.path.as_str().to_owned(),
                    start_line: Some(first.start_line),
                    end_line: Some(first.end_line),
                    title: f.title,
                    suggested_action: f.suggested_action,
                })
            })
            .collect();
        Ok(PriorRevisionContext {
            prior_findings,
            dismissed_findings: dismissed.iter().map(summary).collect(),
            repository_dismissals,
        })
    }
}
