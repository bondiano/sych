//! `/sych keep <N|finding_id>` command handling and shared kept-check persistence logic.

mod http;

use sych_core::config::Execution;
use sych_core::kept_checks::{
    EligibilityContext, EligibleKeptScenario, KeptCheck, KeptCheckState, canonical_dedup_key,
    eligibility,
};
use sych_core::runtime_decision::{RuntimeDecision, RuntimeVerdict};
use sych_core::scm::{ChangeSignal, WebhookEvent};
use sych_core::typed_checks::TypedChecksProfile;
use sych_core::{
    Evidence, EvidenceManifest, FindingId, KeptCheckId, ReviewResult, RunFacts, RunId,
    SchemaVersion, SourceSnapshot, Timestamp,
};
use sych_storage::{ChangeRow, DeliveredSummary, Intent, SaveKeptCheckOutcome, Storage};
use uuid::Uuid;

use super::engine::Engine;

pub use http::{create, list, retire};

/// Context for persisting one finding from a completed run as a repository kept check.
pub(crate) struct KeepTarget<'a> {
    pub(crate) tenant_id: &'a str,
    pub(crate) repository_id: i64,
    pub(crate) access_scope: &'a str,
    pub(crate) source_change_id: Option<i64>,
    pub(crate) source_change_number: Option<u64>,
    pub(crate) run_id: RunId,
    pub(crate) finding_id: FindingId,
    pub(crate) scope_override: &'a [String],
    pub(crate) actor: &'a str,
    pub(crate) now: Timestamp,
}

/// Validates and persists one confirmed executed regression finding as a kept check.
pub(crate) async fn persist_kept_finding(
    storage: &Storage,
    execution: &Execution,
    target: &KeepTarget<'_>,
) -> Result<(KeptCheck, SaveKeptCheckOutcome), String> {
    let result: ReviewResult = storage
        .load_result(target.tenant_id, target.run_id)
        .await
        .map_err(|e| format!("cannot load result of run `{}`: {e}", target.run_id))?;
    let finding = result
        .findings
        .iter()
        .find(|f| f.id == target.finding_id)
        .ok_or_else(|| {
            format!(
                "finding `{}` is not in run `{}`",
                target.finding_id, target.run_id
            )
        })?;
    let facts: RunFacts = storage
        .load_artifact(target.tenant_id, target.run_id, "facts")
        .await
        .unwrap_or_default();
    let evidence = load_run_evidence(storage, target.tenant_id, target.run_id).await;
    let snapshot: Option<SourceSnapshot> = storage
        .load_artifact(target.tenant_id, target.run_id, "source_snapshot")
        .await
        .ok();

    let decision = matching_decision(&facts.runtime_decisions, &finding.evidence_ids);
    let fallback_profile = fallback_profile_for(execution, &facts, decision);
    let profile_cfg = decision
        .and_then(|d| d.head_identity.as_ref().or(d.base_identity.as_ref()))
        .and_then(|id| execution.profiles.get(&id.profile_name))
        .or_else(|| fallback_profile.and_then(|(name, _)| execution.profiles.get(name)));

    let expectations = profile_cfg
        .map(|p| p.expectations.as_slice())
        .unwrap_or_default();
    let policy = profile_cfg.and_then(|p| p.stability.as_ref());
    let fallback_seed = profile_cfg.and_then(|p| p.seed.as_deref());
    let static_typed = profile_cfg
        .and_then(|p| p.typed_checks.as_ref())
        .and_then(TypedChecksProfile::static_plan);

    let mut eligible = eligibility(
        finding,
        &EligibilityContext {
            decision,
            evidence: &evidence,
            expectations,
            policy,
            fallback_profile,
            fallback_seed,
            typed_checks: static_typed.as_ref(),
        },
    )
    .map_err(|reason| reason.to_string())?;

    apply_scope_override(&mut eligible, target.scope_override)?;
    let (source_head_oid, source_base_oid) = source_oids(snapshot.as_ref(), decision);

    let check = KeptCheck {
        schema_version: SchemaVersion,
        check_id: KeptCheckId::new_v7(),
        repository_id: target.repository_id,
        access_scope: target.access_scope.to_owned(),
        dedup_key: eligible.dedup_key,
        state: KeptCheckState::Active,
        title: eligible.title,
        profile_name: eligible.profile_name,
        profile_image_digest: eligible.profile_image_digest,
        scenario: eligible.scenario,
        scope_paths: eligible.scope_paths,
        source_change_id: target.source_change_id,
        source_change_number: target.source_change_number,
        source_head_oid,
        source_base_oid,
        source_run_id: target.run_id,
        source_result_id: result.result_id,
        source_finding_id: finding.id,
        source_fingerprint: finding.fingerprint.clone(),
        created_by: target.actor.to_owned(),
        created_at: target.now,
        retired_by: None,
        retired_reason: None,
        retired_at: None,
    };
    storage
        .save_kept_check(target.tenant_id, &check)
        .await
        .map_err(|e| format!("cannot save kept check: {e}"))
}

fn apply_scope_override(
    eligible: &mut EligibleKeptScenario,
    scope_override: &[String],
) -> Result<(), String> {
    if scope_override.is_empty() {
        return Ok(());
    }

    let mut custom: Vec<String> = scope_override
        .iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    custom.sort();
    custom.dedup();
    if custom.is_empty() {
        return Err("scope_paths must contain at least one non-empty glob".into());
    }

    eligible.scope_paths = custom;
    eligible.dedup_key = canonical_dedup_key(
        &eligible.profile_name,
        &eligible.scenario,
        &eligible.scope_paths,
    );
    Ok(())
}

fn source_oids(
    snapshot: Option<&SourceSnapshot>,
    decision: Option<&RuntimeDecision>,
) -> (String, String) {
    match (snapshot, decision) {
        (Some(snap), _) => (snap.head.to_string(), snap.diff_base.to_string()),
        (None, Some(dec)) => (
            dec.head_identity
                .as_ref()
                .map_or_else(|| "unknown".into(), |i| i.commit_oid.to_string()),
            dec.base_identity
                .as_ref()
                .map_or_else(|| "unknown".into(), |i| i.commit_oid.to_string()),
        ),
        (None, None) => ("unknown".into(), "unknown".into()),
    }
}

async fn load_run_evidence(storage: &Storage, tenant: &str, run_id: RunId) -> Vec<Evidence> {
    let Ok(manifest) = storage
        .load_artifact::<EvidenceManifest>(tenant, run_id, "evidence_manifest")
        .await
    else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(manifest.evidence.len());
    for entry in &manifest.evidence {
        if let Ok(ev) = storage
            .load_artifact::<Evidence>(tenant, run_id, &format!("evidence/{}", entry.evidence_id))
            .await
        {
            out.push(ev);
        }
    }
    out
}

fn matching_decision<'a>(
    decisions: &'a [RuntimeDecision],
    finding_evidence: &[sych_core::EvidenceId],
) -> Option<&'a RuntimeDecision> {
    decisions
        .iter()
        .find(|d| {
            d.verdict == RuntimeVerdict::ConfirmedRegression
                && d.evidence_ids
                    .iter()
                    .any(|id| finding_evidence.contains(id))
        })
        .or_else(|| {
            decisions
                .iter()
                .find(|d| d.verdict == RuntimeVerdict::ConfirmedRegression)
        })
}

fn fallback_profile_for<'a>(
    execution: &'a Execution,
    facts: &'a RunFacts,
    decision: Option<&'a RuntimeDecision>,
) -> Option<(&'a str, &'a str)> {
    if let Some(id) = decision.and_then(|d| d.head_identity.as_ref().or(d.base_identity.as_ref())) {
        return Some((id.profile_name.as_str(), id.runner_image_digest.as_str()));
    }

    for ci in &facts.ci {
        let Some(runner) = ci.runner.as_deref() else {
            continue;
        };
        if let Some((label, image)) = runner.split_once(" in ") {
            let name = label.split(':').next().unwrap_or(label);
            if let Some(p) = execution.profiles.get(name) {
                return Some((name, p.image.as_str()));
            }

            return Some((name, image));
        }
    }
    None
}

impl Engine {
    /// Handles `/sych keep <N|finding_id>` lines from `intent`'s comment by a maintainer
    /// (`WAIVER_PERMISSIONS`). Numeric `N` requires a fresh, non-stale published summary with
    /// persisted `summary_items`; stable finding UUIDs resolve across all completed revisions of
    /// the change (working even after a fix removes the finding from the latest summary).
    pub(super) async fn keep_command(
        &self,
        change: &ChangeRow,
        intent: &Intent,
        actor: Option<&str>,
    ) -> anyhow::Result<()> {
        let storage = &self.app.storage;
        let now = (self.now)();
        let Some(actor) = actor else {
            storage
                .log_event(change.id, None, "SKIPPED", "UNAUTHORIZED_COMMAND", now)
                .await?;
            return Ok(());
        };
        let Ok(WebhookEvent {
            signal: Some(ChangeSignal::Command { argument, .. }),
            comment_created_at,
            ..
        }) = storage.inbox_event(intent.last_inbox_id).await
        else {
            return Ok(());
        };
        let summary = storage.delivered_summary_state(change.id).await?;

        for line in argument.lines() {
            let token = line.split_whitespace().next().unwrap_or("");
            if token.is_empty() {
                continue;
            }

            let resolved =
                resolve_keep_target(storage, change, summary.as_ref(), comment_created_at, token)
                    .await;
            let (run_id, finding_id) = match resolved {
                Ok(pair) => pair,
                Err(why) => {
                    storage
                        .log_event(change.id, None, "KEEP_REFUSED", &why, now)
                        .await?;
                    continue;
                }
            };

            match persist_kept_finding(
                storage,
                &self.app.execution,
                &KeepTarget {
                    tenant_id: &change.partition.tenant_id,
                    repository_id: change.repository_id,
                    access_scope: &change.partition.access_scope,
                    source_change_id: Some(change.id),
                    source_change_number: Some(change.number),
                    run_id,
                    finding_id,
                    scope_override: &[],
                    actor,
                    now,
                },
            )
            .await
            {
                Ok((saved, SaveKeptCheckOutcome::Created)) => {
                    storage
                        .log_event(
                            change.id,
                            Some(&run_id.to_string()),
                            "KEPT_CHECK_SAVED",
                            &saved.check_id.to_string(),
                            now,
                        )
                        .await?;
                }
                Ok((saved, SaveKeptCheckOutcome::Deduplicated)) => {
                    storage
                        .log_event(
                            change.id,
                            Some(&run_id.to_string()),
                            "KEPT_CHECK_DEDUPLICATED",
                            &saved.check_id.to_string(),
                            now,
                        )
                        .await?;
                }
                Err(why) => {
                    storage
                        .log_event(
                            change.id,
                            Some(&run_id.to_string()),
                            "KEEP_REFUSED",
                            &why,
                            now,
                        )
                        .await?;
                }
            }
        }
        Ok(())
    }
}

async fn resolve_keep_target(
    storage: &Storage,
    change: &ChangeRow,
    summary: Option<&DeliveredSummary>,
    comment_created_at: Option<Timestamp>,
    token: &str,
) -> Result<(RunId, FindingId), String> {
    if let Ok(index) = token.parse::<u32>() {
        let Some(summary) = summary else {
            return Err("no delivered summary to resolve problem number from".into());
        };
        if summary.relevance != "CURRENT"
            || summary.observed_generation != Some(summary.desired_generation)
            || summary.claim.generation != summary.desired_generation
        {
            return Err(format!(
                "`{index}`: published summary numbering is stale; use a stable finding UUID"
            ));
        }

        if let (Some(commented), Some(delivered)) = (comment_created_at, summary.finished_at)
            && commented.as_second() < delivered
        {
            return Err(format!(
                "`{index}`: summary was updated after this comment; numbering is ambiguous"
            ));
        }

        let Some(items) = summary.summary_items.as_deref() else {
            return Err(format!(
                "`{index}`: summary has no persisted item numbering; use a stable finding UUID"
            ));
        };
        let Some(item) = items.iter().find(|it| it.index == index) else {
            return Err(format!("`{index}`: no such problem in the current summary"));
        };
        return Ok((item.run_id, item.finding_id));
    }

    if let Ok(uuid) = token.parse::<Uuid>() {
        let finding_id = FindingId(uuid);
        if let Some(run_id) = storage
            .find_finding_run(change.id, &finding_id.to_string())
            .await
            .map_err(|e| e.to_string())?
        {
            return Ok((run_id, finding_id));
        }

        let runs = storage
            .completed_runs_of_change(change.id)
            .await
            .map_err(|e| e.to_string())?;
        for run_id in runs {
            if let Ok(result) = storage
                .load_result(&change.partition.tenant_id, run_id)
                .await
                && result.findings.iter().any(|f| f.id == finding_id)
            {
                return Ok((run_id, finding_id));
            }
        }
        return Err(format!(
            "`{finding_id}`: finding was not found in any completed review of this change"
        ));
    }

    Err(format!(
        "`{token}`: expected a summary problem number N or finding UUID"
    ))
}
