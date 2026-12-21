//! Whole-project model review helpers: deterministic selection, `--continue` state loading,
//! finding carry-forward across unchanged blobs, and bounded advisory synthesis.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;

use serde::Deserialize;
use sych_adapters::git::LocalSnapshot;
use sych_core::analysis::merge_overlapping;
use sych_core::architecture;
use sych_core::broker::{EvidencePacket, Priority};
use sych_core::config::{Budgets, EffectiveConfig, Role};
use sych_core::db_schema;
use sych_core::model::{AttemptRecord, HopRecord, Limits as ModelLimits, Purpose};
use sych_core::project_review::{
    DEFAULT_CHURN_WINDOW_DAYS, DEFAULT_PROJECT_UNITS, PROJECT_SYNTHESIS, ProjectSynthesisDraft,
    ScipFileSignal, SelectionInput, StaticFileSignal, select, synthesis_prompt, validate_synthesis,
};
use sych_core::scan::{HIDDEN_TEXT, SECRET, SUPPLY_CHAIN, scan};
use sych_core::{
    CarriedFile, CodeRef, Finding, FindingCategory, GitObjectId, ProjectReviewMeta, ProjectScope,
    ProjectSynthesis, RepoPath, ReviewPlan, ReviewResult, ReviewUnit, ReviewUnitId, RunFacts,
    RunId, ScopeManifest, Severity, SourceSide, SourceSnapshot, Support, Timestamp, derived_uuid,
    lint_findings,
};
use sych_storage::{
    Partition, RunHandle, RunLedger, Storage, StorageError, StoreConfig, TENANT_LOCAL,
};

use super::checkpoints;
use super::session::Stopped;
use crate::analysis::{Pass, PassStatus};
use crate::args::ContinueTarget;
use crate::backend::Routing;
use crate::errors::Failure;
use crate::storage;

const MAX_CONTINUE_LOOKBACK: i64 = 50;

/// State loaded from an earlier project review for `--continue [RUN]`.
pub(super) struct ContinuedProject {
    pub run_id: RunId,
    /// Unchanged files already model-reviewed in the continuation chain (`path -> (oid, run_id)`).
    pub previously_reviewed: BTreeMap<RepoPath, (GitObjectId, RunId)>,
    /// Verified model findings from the continued run eligible to carry forward on unchanged blobs.
    pub prior_findings: Vec<Finding>,
}

/// Synchronously resolves `--continue [RUN]` before selection and `--estimate`.
pub(super) fn resolve_continuation(
    store: &StoreConfig,
    local_cli: bool,
    access_scope: &str,
    scope: &ProjectScope,
    target: ContinueTarget,
) -> anyhow::Result<ContinuedProject> {
    let partition = Partition {
        tenant_id: TENANT_LOCAL.into(),
        access_scope: access_scope.to_owned(),
    };
    let loaded = storage::block_on(async {
        let storage = if local_cli {
            Storage::open_local(store).await
        } else {
            Storage::open(store).await
        }
        .map_err(|e| Stopped::Failed(e.to_string()))?;
        load_continuation(&storage, &partition, scope, target).await
    })?;
    loaded.map_err(|stopped| match stopped {
        Stopped::Invalid(err) => Failure::invalid(err).into(),
        Stopped::Failed(err) => Failure::no_result(err).into(),
        Stopped::Cancelled => Failure::Cancelled("cancelled".into()).into(),
    })
}

/// Resolves `--continue [RUN]` against the repository partition in `storage`.
pub(super) async fn load_continuation(
    storage: &Storage,
    partition: &Partition,
    scope: &ProjectScope,
    target: ContinueTarget,
) -> Result<ContinuedProject, Stopped> {
    let (run_id, result) = resolve_continued_run(storage, partition, scope, target).await?;
    let mut previously_reviewed = BTreeMap::new();
    if let Some(meta) = &result.project_review {
        for carried in &meta.carried_forward {
            previously_reviewed.insert(
                carried.path.clone(),
                (carried.blob_oid.clone(), carried.from_run_id),
            );
        }
        let completed_paths = reviewed_selected_paths(storage, &partition.tenant_id, run_id).await;
        for selected in &meta.selected {
            if completed_paths.contains(&selected.path) {
                previously_reviewed
                    .insert(selected.path.clone(), (selected.blob_oid.clone(), run_id));
            }
        }
    }

    let prior_findings = result
        .findings
        .into_iter()
        .filter(is_model_finding)
        .collect();
    Ok(ContinuedProject {
        run_id,
        previously_reviewed,
        prior_findings,
    })
}

async fn resolve_continued_run(
    storage: &Storage,
    partition: &Partition,
    scope: &ProjectScope,
    target: ContinueTarget,
) -> Result<(RunId, ReviewResult), Stopped> {
    let failed = |e: &dyn Display| Stopped::Failed(e.to_string());
    match target {
        ContinueTarget::Run(run_id) => {
            let Some(change_key) = storage
                .run_change_key(partition, run_id)
                .await
                .map_err(|e| failed(&e))?
            else {
                return Err(Stopped::Invalid(format!(
                    "--continue {run_id} is not a run of this repository in the store"
                )));
            };
            let result = match storage.load_result(&partition.tenant_id, run_id).await {
                Ok(result) => result,
                Err(StorageError::NotCompleted { state, .. }) => {
                    return Err(Stopped::Invalid(format!(
                        "--continue {run_id} has no completed review result (state {state})"
                    )));
                }
                Err(err) => return Err(failed(&err)),
            };
            let snapshot = storage
                .load_artifact::<SourceSnapshot>(&partition.tenant_id, run_id, "source_snapshot")
                .await
                .ok();
            let is_project = change_key.starts_with("project:")
                || snapshot.as_ref().is_some_and(SourceSnapshot::is_project)
                || result.project_history.is_some()
                || result.project_review.is_some();
            if !is_project {
                return Err(Stopped::Invalid(format!(
                    "--continue {run_id} is not a project review"
                )));
            }

            Ok((run_id, result))
        }
        ContinueTarget::Latest => {
            let candidates = storage
                .completed_project_runs(partition, None, MAX_CONTINUE_LOOKBACK)
                .await
                .map_err(|e| failed(&e))?;
            for candidate_id in candidates {
                let Ok(result) = storage
                    .load_result(&partition.tenant_id, candidate_id)
                    .await
                else {
                    continue;
                };
                let snapshot = storage
                    .load_artifact::<SourceSnapshot>(
                        &partition.tenant_id,
                        candidate_id,
                        "source_snapshot",
                    )
                    .await
                    .ok();
                let prev_paths = snapshot
                    .as_ref()
                    .and_then(|s| s.project.as_ref())
                    .map(|p| p.paths.as_slice())
                    .or_else(|| result.project_history.as_ref().map(|h| h.paths.as_slice()));
                if prev_paths == Some(scope.paths.as_slice()) {
                    return Ok((candidate_id, result));
                }
            }
            Err(Stopped::Invalid(
                "--continue found no earlier completed project review for this scope".into(),
            ))
        }
    }
}

#[derive(Deserialize)]
struct StoredPackets {
    packets: Vec<EvidencePacket>,
}

#[derive(Deserialize)]
struct StoredAnalysis {
    #[serde(default)]
    passes: Vec<StoredPass>,
    #[serde(default)]
    discovered: Vec<StoredDiscovered>,
}

#[derive(Deserialize)]
struct StoredPass {
    template: String,
    #[serde(default)]
    packets: Vec<usize>,
    status: StoredPassStatus,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "SCREAMING_SNAKE_CASE")]
enum StoredPassStatus {
    Done,
    Split,
    Failed {},
}

#[derive(Deserialize)]
struct StoredDiscovered {
    #[serde(default)]
    batch: Vec<usize>,
    audit: Option<serde_json::Value>,
}

/// Returns the selected file paths whose discovery passes actually succeeded in `run_id`, so a
/// failed or budget-stopped unit is never silently skipped by `--continue`.
async fn reviewed_selected_paths(
    storage: &Storage,
    tenant_id: &str,
    run_id: RunId,
) -> BTreeSet<RepoPath> {
    let Ok(packets) = storage
        .load_artifact::<StoredPackets>(tenant_id, run_id, "context_packets")
        .await
    else {
        return BTreeSet::new();
    };
    let Ok(analysis) = storage
        .load_artifact::<StoredAnalysis>(tenant_id, run_id, "analysis")
        .await
    else {
        return BTreeSet::new();
    };

    let searched_packets: BTreeSet<usize> = analysis
        .discovered
        .iter()
        .filter(|d| d.audit.is_none())
        .flat_map(|d| d.batch.iter().copied())
        .collect();
    let failed_packets: BTreeSet<usize> = analysis
        .passes
        .iter()
        .filter(|p| {
            matches!(p.status, StoredPassStatus::Failed {})
                && (p.template.starts_with("project_discovery")
                    || p.template.starts_with("discovery"))
        })
        .flat_map(|p| p.packets.iter().copied())
        .collect();

    let mut path_packets: BTreeMap<RepoPath, Vec<usize>> = BTreeMap::new();
    for (idx, packet) in packets.packets.iter().enumerate() {
        for fragment in &packet.fragments {
            if fragment.priority == Priority::Required && fragment.code_ref.side == SourceSide::Head
            {
                path_packets
                    .entry(fragment.code_ref.path.clone())
                    .or_default()
                    .push(idx);
            }
        }
    }

    path_packets
        .into_iter()
        .filter(|(_, indices)| {
            !indices.is_empty()
                && indices.iter().all(|i| searched_packets.contains(i))
                && !indices.iter().any(|i| failed_packets.contains(i))
        })
        .map(|(path, _)| path)
        .collect()
}

/// Static checks (security scan, architecture, lint, schema lint) re-run fresh on every project
/// review; only model-produced findings are carried forward from a continued run.
fn is_model_finding(finding: &Finding) -> bool {
    if let Some(rule) = finding.rule_id.as_deref()
        && (matches!(rule, SECRET | HIDDEN_TEXT | SUPPLY_CHAIN)
            || rule.starts_with("ARCH-")
            || rule.starts_with("DB-"))
    {
        return false;
    }

    // Lint and unruled architecture findings have `rule_id == None` and `Support::StaticTrace`
    // while model findings from `verify@11` carry `limitations` stating the verification policy.
    !(finding.rule_id.is_none()
        && finding.support == Support::StaticTrace
        && !finding
            .limitations
            .iter()
            .any(|l| l.contains("CONFIRMED by the verification policy")))
}

/// Counts free static findings (#218) per repository path for risk scoring, separating severe
/// findings (defects, rule violations, `MEDIUM+`) from low-severity linter style diagnostics.
fn static_finding_counts(
    snap: &LocalSnapshot,
    effective: &EffectiveConfig,
    facts: &RunFacts,
    now: Timestamp,
) -> BTreeMap<String, StaticFileSignal> {
    let language = effective.repository.config.review.language;
    let fixture_paths = &effective.repository.config.review.fixture_paths;
    let mut all = scan(&snap.manifest, snap, fixture_paths, language);
    let changed = |path: &str| {
        snap.manifest
            .files
            .iter()
            .any(|f| f.new.as_ref().is_some_and(|s| s.path.as_str() == path))
    };
    all.extend(architecture::findings(
        &facts.architecture,
        &effective.repository.rules,
        &changed,
        true,
        language,
        now,
    ));
    all.extend(lint_findings(
        &facts.lint,
        &snap.manifest,
        fixture_paths,
        language,
    ));
    all.extend(db_schema::findings(
        &facts.db_schema,
        &effective.repository.rules,
        &[],
        &effective.repository.effective_schema_lint_config(),
        language,
        now,
    ));

    let mut counts: BTreeMap<String, StaticFileSignal> = BTreeMap::new();
    for finding in &all {
        let severe = matches!(
            finding.category,
            FindingCategory::Defect | FindingCategory::RuleViolation
        ) || finding.severity >= Severity::Medium;
        let mut paths = BTreeSet::new();
        for anchor in &finding.anchors {
            paths.insert(anchor.path.as_str());
        }
        if paths.is_empty() && !finding.scope.is_empty() {
            paths.insert(finding.scope.as_str());
        }

        for path in paths {
            let entry = counts.entry(path.to_owned()).or_default();
            entry.total = entry.total.saturating_add(1);
            if severe {
                entry.severe = entry.severe.saturating_add(1);
            }
        }
    }
    counts
}

/// Builds the narrowed [`ReviewPlan`], selection metadata, and selected path set for a
/// `--project` review with models.
pub(super) fn select_project_plan(
    snap: &LocalSnapshot,
    effective: &EffectiveConfig,
    facts: &RunFacts,
    scip: &BTreeMap<String, ScipFileSignal>,
    continued: Option<&ContinuedProject>,
    max_units: Option<usize>,
    now: Timestamp,
) -> (ReviewPlan, ProjectReviewMeta, BTreeSet<RepoPath>) {
    let window_days = DEFAULT_CHURN_WINDOW_DAYS;
    let max_units = max_units.unwrap_or(DEFAULT_PROJECT_UNITS);
    let churn = snap.file_churn(window_days);
    let static_findings = static_finding_counts(snap, effective, facts, now);
    let empty_prev = BTreeMap::new();
    let outcome = select(&SelectionInput {
        manifest: &snap.manifest,
        churn: &churn,
        static_findings: &static_findings,
        scip,
        fixture_paths: &effective.repository.config.review.fixture_paths,
        previous_reviewed: continued.map_or(&empty_prev, |c| &c.previously_reviewed),
        continued_from: continued.map(|c| c.run_id),
        window_days,
        max_units,
    });

    let units: Vec<ReviewUnit> = outcome
        .meta
        .selected
        .iter()
        .map(|s| ReviewUnit {
            id: ReviewUnitId(derived_uuid(&[
                "unit",
                &snap.snapshot.id.0.to_string(),
                s.path.as_str(),
            ])),
            title: s.path.to_string(),
            paths: vec![s.path.clone()],
            risk_hints: Vec::new(),
        })
        .collect();
    let requested_profiles = effective
        .repository
        .config
        .review
        .profiles
        .iter()
        .filter_map(|p| serde_json::to_value(p).ok())
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    let plan = ReviewPlan {
        source_snapshot_id: snap.snapshot.id.clone(),
        scope: ScopeManifest {
            revision: 1,
            units,
            required_obligation_ids: Vec::new(),
            requested_profiles,
            excluded: outcome.excluded,
        },
        obligations: Vec::new(),
        preferences: Vec::new(),
        unreviewed: outcome.unreviewed,
        omissions: snap.manifest.omissions.clone(),
        limit_reached: false,
    };
    (plan, outcome.meta, outcome.selected_paths)
}

/// Re-binds and verifies prior model findings whose anchored files are still unchanged in
/// `carried`, so `--continue` preserves cumulative verified findings without re-paying.
pub(super) fn carry_forward_findings(
    snap: &LocalSnapshot,
    carried: &[CarriedFile],
    prior: &[Finding],
) -> Vec<Finding> {
    if carried.is_empty() || prior.is_empty() {
        return Vec::new();
    }

    let carried_map: BTreeMap<&RepoPath, &GitObjectId> =
        carried.iter().map(|c| (&c.path, &c.blob_oid)).collect();
    // Re-bind any anchor whose blob and line slice are unchanged in HEAD; cross-file anchors
    // (such as callers or helper files cited alongside a carried-forward unit) stay valid as long
    // as their own HEAD blob and content hash still match.
    let rebind = |anchor: &CodeRef| -> Option<CodeRef> {
        let fresh = snap
            .code_ref(
                anchor.side,
                &anchor.path,
                anchor.start_line,
                anchor.end_line,
            )
            .ok()?;
        let carried_ok = carried_map
            .get(&anchor.path)
            .is_none_or(|expected| fresh.blob_oid == **expected);
        (carried_ok
            && fresh.blob_oid == anchor.blob_oid
            && fresh.content_sha256 == anchor.content_sha256)
            .then_some(fresh)
    };

    let mut kept = Vec::new();
    for finding in prior {
        if finding.anchors.is_empty()
            || !finding
                .anchors
                .iter()
                .any(|a| carried_map.contains_key(&a.path))
        {
            continue;
        }

        let Some(anchors) = finding
            .anchors
            .iter()
            .map(rebind)
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        let mut cloned = finding.clone();
        cloned.anchors = anchors;
        if let Some(change) = &mut cloned.suggested_change {
            match rebind(&change.code) {
                Some(fresh) => change.code = fresh,
                None => cloned.suggested_change = None,
            }
        }

        for other in &mut cloned.also {
            other.anchors = other.anchors.iter().filter_map(rebind).collect();
        }
        kept.push(cloned);
    }
    merge_overlapping(kept)
}

/// Output of the bounded advisory synthesis pass.
pub(super) struct SynthesisOutcome {
    pub synthesis: Option<ProjectSynthesis>,
    pub pass: Pass,
    pub attempts: Vec<AttemptRecord>,
    pub hops: Vec<HopRecord>,
}

/// Runs one bounded advisory synthesis call (`project_synthesis@1`, role `Explainer`) over
/// verified findings and static-fact counts (never source code). Never changes `recommendation`
/// or `coverage`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn synthesize(
    storage: &Storage,
    run: &RunHandle,
    model: &Routing,
    budgets: &Budgets,
    parent: Option<RunId>,
    result: &ReviewResult,
    facts: &RunFacts,
    meta: &ProjectReviewMeta,
    deadline: Option<Timestamp>,
) -> SynthesisOutcome {
    let (prompt, id_map) = synthesis_prompt(result, facts, meta);
    let limits = ModelLimits::new(budgets, Purpose::Project);
    let reuse = checkpoints::parent(storage, run, parent).await;
    let ledger = RunLedger::new(storage, run, Timestamp::now);
    let router = model.router(&ledger, run.id, Purpose::Project, limits, deadline, reuse);
    let outcome = router
        .structured::<ProjectSynthesisDraft>(Role::Explainer, &prompt, "project_synthesis")
        .await;
    let (synthesis, status) = match outcome.value {
        Ok(draft) => {
            let validated = validate_synthesis(draft, &id_map);
            let keep = (!validated.summary.is_empty() || !validated.themes.is_empty())
                .then_some(validated);
            (keep, PassStatus::Done)
        }
        Err(failure) => {
            tracing::warn!(run = %run.id, ?failure, "project synthesis pass did not complete");
            (None, PassStatus::Failed { failure })
        }
    };
    let pass = Pass {
        template: PROJECT_SYNTHESIS.to_owned(),
        packets: Vec::new(),
        obligation_id: None,
        rule_ids: Vec::new(),
        status,
        attempt_ids: outcome.attempts.iter().map(|a| a.attempt_id).collect(),
        reused_from: outcome.reused_from,
        saved: outcome.saved,
        checkpoint_error: outcome.unkept,
    };
    SynthesisOutcome {
        synthesis,
        pass,
        attempts: outcome.attempts,
        hops: outcome.hops,
    }
}
