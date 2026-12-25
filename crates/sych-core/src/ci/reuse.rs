//! Strict revision, environment, and command/config matching and cross-run reuse of CI evidence.
//!
//! Evidence is reused ONLY when tested revision (`HEAD` and, for synthetic merge commits,
//! `target_tip`), environment, and command/config identity match. Any mismatch is reported as
//! unmatched / `UNKNOWN`, never silently carried over.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::{
    CiArtifactStatus, CiBindingKind, CiCheckOutcome, CiCheckRun, CiFacts, CiGap, CiManifest,
    CiMatchStatus, CiMismatchReason, STALE, UNBOUND,
};
use crate::{RunId, Sha256Digest, SourceSnapshot};

/// Expected environment and command/config identity for a CI check or report.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CiConfigExpectation {
    pub name: String,
    pub workflow: Option<String>,
    pub stage: Option<String>,
    pub toolchain: Option<String>,
    pub target: Option<String>,
    pub environment: Option<String>,
    pub command: Option<String>,
    pub features: Vec<String>,
    pub config_sha256: Option<Sha256Digest>,
    pub require_artifact: bool,
}

/// Outcome of evaluating prior run CI evidence for reuse in a successor or local re-review (`#219`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CiReuseOutcome {
    pub reused_facts: Vec<CiFacts>,
    pub reused_checks: Vec<CiCheckRun>,
    /// Prior check runs that could NOT be reused, kept with their explicit `Unmatched` reasons.
    pub rejected_checks: Vec<CiCheckRun>,
    /// Concrete `CI_*` gaps naming every prior report/check that could not be reused.
    pub unmatched_gaps: Vec<CiGap>,
}

fn push_reason(reasons: &mut Vec<CiMismatchReason>, reason: CiMismatchReason) {
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}

fn normalized_features(features: &[String]) -> Vec<String> {
    let mut sorted: Vec<String> = features
        .iter()
        .map(|f| f.trim().to_owned())
        .filter(|f| !f.is_empty())
        .collect();
    sorted.sort();
    sorted.dedup();
    sorted
}

fn matches_optional(expected: Option<&str>, actual: Option<&str>) -> bool {
    match expected.map(str::trim).filter(|s| !s.is_empty()) {
        None => true,
        Some(exp) => actual.map(str::trim) == Some(exp),
    }
}

fn check_revision_reasons(
    check: &CiCheckRun,
    snapshot: &SourceSnapshot,
    reasons: &mut Vec<CiMismatchReason>,
) {
    let head = snapshot.head.hex();
    let target_tip = snapshot.target_tip.hex();
    match check.revision.binding {
        CiBindingKind::SourceHead => {
            if check.revision.source_head_sha != head
                || check.revision.tested_sha.as_deref() != Some(head)
            {
                push_reason(reasons, CiMismatchReason::StaleRevision);
            }
        }
        CiBindingKind::MergeResult => {
            if check.revision.source_head_sha != head {
                push_reason(reasons, CiMismatchReason::StaleRevision);
            }

            if check.revision.target_tip_sha.as_deref() != Some(target_tip) {
                push_reason(reasons, CiMismatchReason::TargetTipDrift);
            }
        }
        CiBindingKind::Unverified => {
            if check.revision.synthetic_merge {
                push_reason(reasons, CiMismatchReason::SyntheticMergeUnverified);
            } else if (!check.revision.execution_sha.is_empty()
                && check.revision.execution_sha != head)
                || (!check.revision.source_head_sha.is_empty()
                    && check.revision.source_head_sha != head)
            {
                push_reason(reasons, CiMismatchReason::StaleRevision);
            } else {
                push_reason(reasons, CiMismatchReason::UnprovenCheckout);
            }
        }
    }
}

fn check_expectation_reasons(
    check: &CiCheckRun,
    exp: &CiConfigExpectation,
    reasons: &mut Vec<CiMismatchReason>,
) {
    if !matches_optional(
        exp.toolchain.as_deref(),
        check.environment.toolchain.as_deref(),
    ) || !matches_optional(exp.target.as_deref(), check.environment.target.as_deref())
        || !matches_optional(
            exp.environment.as_deref(),
            check.environment.environment.as_deref(),
        )
    {
        push_reason(reasons, CiMismatchReason::EnvironmentMismatch);
    }

    let features_ok = exp.features.is_empty()
        || normalized_features(&exp.features)
            == normalized_features(&check.command_config.features);
    let config_hash_ok = match &exp.config_sha256 {
        None => true,
        Some(expected_hash) => check.command_config.config_sha256.as_ref() == Some(expected_hash),
    };
    if !matches_optional(
        exp.workflow.as_deref(),
        check.command_config.workflow.as_deref(),
    ) || !matches_optional(exp.stage.as_deref(), check.command_config.stage.as_deref())
        || !matches_optional(
            exp.command.as_deref(),
            check.command_config.command.as_deref(),
        )
        || !features_ok
        || !config_hash_ok
    {
        push_reason(reasons, CiMismatchReason::CommandConfigMismatch);
    }
}

/// Evaluates whether a normalized [`CiCheckRun`] matches the reviewed snapshot and optional
/// expected environment/config configuration, setting `match_status` and recomputing
/// `identity_sha256`.
pub fn evaluate_check_run(
    check: &mut CiCheckRun,
    snapshot: &SourceSnapshot,
    expected: Option<&CiConfigExpectation>,
) {
    let mut reasons = Vec::new();
    check_revision_reasons(check, snapshot, &mut reasons);

    // 2. Execution outcome status.
    match check.outcome {
        CiCheckOutcome::Passed => {}
        CiCheckOutcome::Failed => {
            if check.allow_failure == Some(true) {
                push_reason(&mut reasons, CiMismatchReason::AllowFailureUnverified);
            }
        }
        CiCheckOutcome::Skipped => push_reason(&mut reasons, CiMismatchReason::JobSkipped),
        CiCheckOutcome::Cancelled => push_reason(&mut reasons, CiMismatchReason::JobCancelled),
        CiCheckOutcome::InfrastructureFailure => {
            push_reason(&mut reasons, CiMismatchReason::InfrastructureFailure);
        }
        CiCheckOutcome::Incomplete => push_reason(&mut reasons, CiMismatchReason::JobIncomplete),
        CiCheckOutcome::Unknown => push_reason(&mut reasons, CiMismatchReason::UnprovenCheckout),
    }

    // 3. Artifact availability.
    match &check.artifact_status {
        CiArtifactStatus::Present { .. } => {}
        CiArtifactStatus::NotExpected => {
            if expected.is_some_and(|e| e.require_artifact) {
                push_reason(&mut reasons, CiMismatchReason::ArtifactMissing);
            }
        }
        CiArtifactStatus::Missing { .. } => {
            push_reason(&mut reasons, CiMismatchReason::ArtifactMissing);
        }
        CiArtifactStatus::Expired { .. } => {
            push_reason(&mut reasons, CiMismatchReason::ArtifactExpired);
        }
    }

    // 4. Environment & command/config identity match.
    if let Some(exp) = expected {
        check_expectation_reasons(check, exp, &mut reasons);
    }

    check.match_status = if reasons.is_empty() {
        CiMatchStatus::Matched
    } else {
        CiMatchStatus::Unmatched { reasons }
    };
    check.refresh_identity();
}

/// Evaluates whether an imported or authenticated [`CiFacts`] report satisfies revision,
/// environment, and command/config expectations for `snapshot`.
#[must_use]
pub fn evaluate_facts_expectation(
    facts: &CiFacts,
    snapshot: &SourceSnapshot,
    expected: &CiConfigExpectation,
) -> Vec<CiMismatchReason> {
    let mut reasons = Vec::new();
    if let Some(origin) = &facts.origin {
        match origin.binding {
            CiBindingKind::SourceHead => {
                if origin.source_head_sha != snapshot.head.hex() {
                    push_reason(&mut reasons, CiMismatchReason::StaleRevision);
                }
            }
            CiBindingKind::MergeResult => {
                if origin.source_head_sha != snapshot.head.hex() {
                    push_reason(&mut reasons, CiMismatchReason::StaleRevision);
                }

                if origin.target_tip_sha.as_deref() != Some(snapshot.target_tip.hex()) {
                    push_reason(&mut reasons, CiMismatchReason::TargetTipDrift);
                }
            }
            CiBindingKind::Unverified => {
                push_reason(&mut reasons, CiMismatchReason::UnprovenCheckout);
            }
        }
        if let Some(conclusion) = origin.job_conclusion.as_deref() {
            match conclusion {
                "skipped" => push_reason(&mut reasons, CiMismatchReason::JobSkipped),
                "cancelled" | "canceled" => {
                    push_reason(&mut reasons, CiMismatchReason::JobCancelled);
                }
                "timed_out" | "startup_failure" | "stale" | "action_required" => {
                    push_reason(&mut reasons, CiMismatchReason::InfrastructureFailure);
                }
                "failure" | "failed" if origin.allow_failure == Some(true) => {
                    push_reason(&mut reasons, CiMismatchReason::AllowFailureUnverified);
                }
                _ => {}
            }
        }
    } else if !facts.bound_to(snapshot) {
        if facts.manifest.is_none() {
            push_reason(&mut reasons, CiMismatchReason::UnprovenCheckout);
        } else if facts
            .manifest
            .as_ref()
            .and_then(|m| m.tested(&snapshot.head))
            == Some(snapshot.head.clone())
        {
            push_reason(&mut reasons, CiMismatchReason::TargetTipDrift);
        } else {
            push_reason(&mut reasons, CiMismatchReason::StaleRevision);
        }
    }

    let manifest = facts.manifest.as_ref();
    let actual_toolchain = manifest.map(|m| m.toolchain.as_str());
    let actual_target = manifest.map(|m| m.target.as_str());
    let actual_env = facts
        .origin
        .as_ref()
        .and_then(|o| o.environment_name.as_deref())
        .or_else(|| manifest.and_then(|m| m.environment.as_deref()));
    if !matches_optional(expected.toolchain.as_deref(), actual_toolchain)
        || !matches_optional(expected.target.as_deref(), actual_target)
        || !matches_optional(expected.environment.as_deref(), actual_env)
    {
        push_reason(&mut reasons, CiMismatchReason::EnvironmentMismatch);
    }

    let actual_workflow = facts.origin.as_ref().map(|o| o.workflow.as_str());
    let actual_command = manifest.and_then(|m| m.command.as_deref());
    let actual_features = manifest.map(|m| m.features.as_slice()).unwrap_or_default();
    let actual_config_hash = facts
        .origin
        .as_ref()
        .and_then(|o| o.config_sha256.clone())
        .or_else(|| manifest.and_then(CiManifest::parsed_config_sha256));
    let features_ok = expected.features.is_empty()
        || normalized_features(&expected.features) == normalized_features(actual_features);
    let config_hash_ok = match &expected.config_sha256 {
        None => true,
        Some(exp_hash) => actual_config_hash.as_ref() == Some(exp_hash),
    };
    if !matches_optional(expected.workflow.as_deref(), actual_workflow)
        || !matches_optional(expected.command.as_deref(), actual_command)
        || !features_ok
        || !config_hash_ok
    {
        push_reason(&mut reasons, CiMismatchReason::CommandConfigMismatch);
    }

    reasons
}

fn reuse_prior_fact(
    parent_run: RunId,
    prior: &CiFacts,
    snapshot: &SourceSnapshot,
    current_config_hashes: &BTreeMap<String, Sha256Digest>,
    expectations: &[CiConfigExpectation],
    out: &mut CiReuseOutcome,
) {
    let mut exp = expectations
        .iter()
        .find(|e| {
            e.name == prior.report
                || prior
                    .origin
                    .as_ref()
                    .is_some_and(|o| o.job_name == e.name || o.report_path == e.name)
        })
        .cloned()
        .unwrap_or_else(|| CiConfigExpectation {
            name: prior.report.clone(),
            ..CiConfigExpectation::default()
        });

    let mut missing_current_config = false;
    if exp.config_sha256.is_none()
        && prior
            .origin
            .as_ref()
            .and_then(|o| o.config_sha256.as_ref())
            .is_some()
    {
        let current = prior
            .origin
            .as_ref()
            .and_then(|o| current_config_hashes.get(&o.workflow))
            .or_else(|| current_config_hashes.get("__ci_config__"));
        if let Some(current_hash) = current {
            exp.config_sha256 = Some(current_hash.clone());
        } else {
            missing_current_config = true;
        }
    } else if exp.config_sha256.is_none()
        && prior
            .manifest
            .as_ref()
            .and_then(CiManifest::parsed_config_sha256)
            .is_some()
    {
        if let Some(current_hash) = current_config_hashes.get("__ci_config__") {
            exp.config_sha256 = Some(current_hash.clone());
        } else {
            missing_current_config = true;
        }
    }

    let mut reasons = evaluate_facts_expectation(prior, snapshot, &exp);
    if missing_current_config {
        push_reason(&mut reasons, CiMismatchReason::CommandConfigMismatch);
    }

    if prior
        .limitations
        .iter()
        .any(|l| l.starts_with(STALE) || l.starts_with(UNBOUND))
    {
        push_reason(&mut reasons, CiMismatchReason::StaleRevision);
    }

    if reasons.is_empty() {
        let mut reused = prior.clone();
        reused.source_snapshot_id = snapshot.id.clone();
        if let Some(origin) = &mut reused.origin {
            origin.reused_from = Some(parent_run);
        } else {
            let marker = format!(
                "CI_REUSED_FROM {parent_run}: matched revision, environment and config identity"
            );
            if !reused.limitations.contains(&marker) {
                reused.limitations.push(marker);
            }
        }

        out.reused_facts.push(reused);
    } else {
        let primary = reasons[0];
        let mut detail = format!(
            "prior run {parent_run} CI report not reused: {}",
            reasons
                .iter()
                .map(|r| r.detail())
                .collect::<Vec<_>>()
                .join("; ")
        );
        if let Some(url) = prior.job_url() {
            let _ = write!(detail, "; job={url}");
        }

        out.unmatched_gaps.push(CiGap {
            report: prior.report.clone(),
            code: primary.gap_code().to_owned(),
            detail,
        });
    }
}

fn reuse_prior_check(
    parent_run: RunId,
    prior: &CiCheckRun,
    snapshot: &SourceSnapshot,
    current_config_hashes: &BTreeMap<String, Sha256Digest>,
    expectations: &[CiConfigExpectation],
    out: &mut CiReuseOutcome,
) {
    let mut exp = expectations
        .iter()
        .find(|e| e.name == prior.name)
        .cloned()
        .unwrap_or_else(|| CiConfigExpectation {
            name: prior.name.clone(),
            ..CiConfigExpectation::default()
        });

    let mut missing_current_config = false;
    if exp.config_sha256.is_none() && prior.command_config.config_sha256.is_some() {
        let current = prior
            .command_config
            .workflow
            .as_deref()
            .and_then(|wf| current_config_hashes.get(wf))
            .or_else(|| current_config_hashes.get("__ci_config__"));
        if let Some(current_hash) = current {
            exp.config_sha256 = Some(current_hash.clone());
        } else {
            missing_current_config = true;
        }
    }

    let mut candidate = prior.clone();
    candidate.source_snapshot_id = snapshot.id.clone();
    evaluate_check_run(&mut candidate, snapshot, Some(&exp));
    if missing_current_config {
        match &mut candidate.match_status {
            CiMatchStatus::Matched => {
                candidate.match_status = CiMatchStatus::Unmatched {
                    reasons: vec![CiMismatchReason::CommandConfigMismatch],
                };
            }
            CiMatchStatus::Unmatched { reasons } => {
                push_reason(reasons, CiMismatchReason::CommandConfigMismatch);
            }
        }
    }

    if candidate.is_matched() {
        candidate.reused_from = Some(parent_run);
        out.reused_checks.push(candidate);
    } else {
        candidate.reused_from = None;
        if let Some(mut gap) = candidate.to_gap() {
            gap.detail = format!("prior run {parent_run} check not reused: {}", gap.detail);
            out.unmatched_gaps.push(gap);
        }

        out.rejected_checks.push(candidate);
    }
}

/// Inputs to [`reuse_parent_ci`] evaluating prior run CI facts and check runs for strict reuse.
pub struct CiReuseInput<'a> {
    pub parent_run: RunId,
    pub prior_facts: &'a [CiFacts],
    pub prior_checks: &'a [CiCheckRun],
    pub snapshot: &'a SourceSnapshot,
    pub current_config_hashes: &'a BTreeMap<String, Sha256Digest>,
    pub expectations: &'a [CiConfigExpectation],
    pub already_supplied_reports: &'a [String],
    pub already_supplied_checks: &'a [String],
}

/// Evaluates prior run CI facts and check runs for strict reuse (`#219` and server successors).
///
/// Reuses an item ONLY when tested revision, environment, and command/config identity match
/// `snapshot`, `current_config_hashes`, and `expectations`. Any unmatched item produces a
/// concrete `CI_*` gap so unmatched evidence is reported as `UNKNOWN`.
#[must_use]
pub fn reuse_parent_ci(input: &CiReuseInput<'_>) -> CiReuseOutcome {
    let mut out = CiReuseOutcome::default();

    for prior in input.prior_facts {
        let key = prior
            .origin
            .as_ref()
            .map_or(prior.report.as_str(), |o| o.report_path.as_str());
        if input
            .already_supplied_reports
            .iter()
            .any(|r| r == key || r == &prior.report)
        {
            continue;
        }

        reuse_prior_fact(
            input.parent_run,
            prior,
            input.snapshot,
            input.current_config_hashes,
            input.expectations,
            &mut out,
        );
    }

    for prior in input.prior_checks {
        if input
            .already_supplied_checks
            .iter()
            .any(|n| n == &prior.name)
        {
            continue;
        }

        reuse_prior_check(
            input.parent_run,
            prior,
            input.snapshot,
            input.current_config_hashes,
            input.expectations,
            &mut out,
        );
    }

    out
}
