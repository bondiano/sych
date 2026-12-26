//! Pure eligibility, canonical deduplication, diff-scope selection, replay classification, and
//! reintroduced finding construction for kept regression checks (`#362`).

use std::collections::BTreeSet;

use crate::invariants::{InvariantLink, InvariantVerificationKind};
use crate::runtime_decision::{RuntimeDecision, RuntimeVerdict};
use crate::{
    BindingKind, CodeRef, DiffManifest, EvidenceId, EvidenceKind, Finding, FindingCategory,
    FindingId, Lifecycle, SchemaVersion, Severity, Sha256Digest, SourceSide, SourceSnapshotId,
    Support, TrustClass, Validity, canonical_sha256, derived_uuid, glob_match, sha256,
};

use super::{
    EligibilityContext, EligibleKeptScenario, KeepRefusalReason, KeptCheck,
    KeptCheckInconclusiveReason, KeptCheckOrigin, KeptCheckReplayStatus, KeptCheckState,
    KeptScenario,
};

/// Validates whether `finding` is eligible to be persisted as a kept regression check.
///
/// Accepts **only** confirmed `ExecutedRegression` findings backed by `ExecutedCounterexample`,
/// a declarative `FocusedTestSpec`, and a reproducible passing-base / failing-head counterexample.
/// Static-only findings and hypotheses are always refused.
///
/// # Errors
/// Returns a [`KeepRefusalReason`] explaining why the finding cannot be kept.
pub fn eligibility(
    finding: &Finding,
    ctx: &EligibilityContext<'_>,
) -> Result<EligibleKeptScenario, KeepRefusalReason> {
    if finding.support != Support::ExecutedCounterexample {
        return Err(KeepRefusalReason::NotExecutedRegression);
    }

    let Some(link) = finding.invariant.as_ref() else {
        return Err(KeepRefusalReason::NotExecutedRegression);
    };
    if link.verification_kind != InvariantVerificationKind::ExecutedRegression {
        return Err(KeepRefusalReason::NotExecutedRegression);
    }

    let Some(focused_test) = link.focused_test.as_ref() else {
        return Err(KeepRefusalReason::MissingFocusedTest);
    };
    if focused_test.name.trim().is_empty() || focused_test.invariant_statement.trim().is_empty() {
        return Err(KeepRefusalReason::MissingFocusedTest);
    }

    let confirmed_decision = ctx
        .decision
        .filter(|d| d.verdict == RuntimeVerdict::ConfirmedRegression);
    let has_valid_head_evidence = finding.evidence_ids.iter().any(|id| {
        ctx.evidence.iter().any(|ev| {
            ev.id == *id
                && ev.kind == EvidenceKind::Test
                && ev.trust_class == TrustClass::DerivedLocal
                && ev.binding.kind == BindingKind::Environment
                && ev.validity == Validity::Valid
                && ev.binding.tested_oid.is_some()
                && ev.binding.tested_oid == ev.binding.head_oid
        })
    });
    let has_base_diff_evidence = confirmed_decision.is_some()
        || (has_valid_head_evidence
            && finding.evidence_ids.iter().any(|id| {
                ctx.evidence.iter().any(|ev| {
                    ev.id == *id
                        && ev
                            .limitations
                            .iter()
                            .any(|l| l.starts_with("BASE_DIFFERS:"))
                })
            }));
    if !has_base_diff_evidence {
        return Err(KeepRefusalReason::UnreproducedCounterexample);
    }

    let (profile_name, profile_image_digest, seed) = if let Some(dec) = confirmed_decision
        && let Some(id) = dec.head_identity.as_ref().or(dec.base_identity.as_ref())
    {
        (
            id.profile_name.clone(),
            id.runner_image_digest.clone(),
            id.seed
                .clone()
                .or_else(|| ctx.fallback_seed.map(str::to_owned)),
        )
    } else if let Some((name, image)) = ctx.fallback_profile {
        (
            name.to_owned(),
            image.to_owned(),
            ctx.fallback_seed.map(str::to_owned),
        )
    } else {
        return Err(KeepRefusalReason::MissingProfile);
    };
    if profile_name.trim().is_empty() || profile_image_digest.trim().is_empty() {
        return Err(KeepRefusalReason::MissingProfile);
    }

    let mut scope_set: BTreeSet<String> = BTreeSet::new();
    for anchor in finding.anchors.iter().chain(&link.affected_changes) {
        scope_set.insert(anchor.path.as_str().to_owned());
    }
    let scope_paths: Vec<String> = scope_set.into_iter().collect();
    if scope_paths.is_empty() {
        return Err(KeepRefusalReason::InvalidScope);
    }

    let scenario = KeptScenario {
        schema_version: SchemaVersion,
        focused_test: focused_test.clone(),
        expectations: ctx.expectations.to_vec(),
        policy: ctx.policy.cloned().unwrap_or_default(),
        seed,
        typed_checks: ctx.typed_checks.cloned(),
    };
    let dedup_key = canonical_dedup_key(&profile_name, &scenario, &scope_paths);
    Ok(EligibleKeptScenario {
        title: finding.title.clone(),
        profile_name,
        profile_image_digest,
        scenario,
        scope_paths,
        dedup_key,
    })
}

/// Canonical deduplication key over `(profile_name, scenario, normalized_scope_paths)`.
#[must_use]
pub fn canonical_dedup_key(
    profile_name: &str,
    scenario: &KeptScenario,
    scope_paths: &[String],
) -> Sha256Digest {
    let mut normalized: Vec<&str> = scope_paths.iter().map(String::as_str).collect();
    normalized.sort_unstable();
    normalized.dedup();
    canonical_sha256(&(profile_name, scenario, &normalized))
        .unwrap_or_else(|_| sha256(profile_name.as_bytes()))
}

/// Returns every `Active` kept check whose `scope_paths` matches at least one changed file
/// (`old` or `new` side) in `manifest`. Retired checks and unrelated changes produce no replay.
#[must_use]
pub fn select_relevant_checks<'a>(
    checks: &'a [KeptCheck],
    manifest: &DiffManifest,
) -> Vec<&'a KeptCheck> {
    let changed_paths: Vec<&str> = manifest
        .files
        .iter()
        .flat_map(|f| [&f.old, &f.new].into_iter().flatten())
        .map(|s| s.path.as_str())
        .collect();
    checks
        .iter()
        .filter(|check| {
            check.state == KeptCheckState::Active
                && check
                    .scope_paths
                    .iter()
                    .any(|pattern| changed_paths.iter().any(|path| glob_match(pattern, path)))
        })
        .collect()
}

/// Maps a multi-round [`RuntimeDecision`] into a [`KeptCheckReplayStatus`].
#[must_use]
pub fn classify_replay_decision(decision: &RuntimeDecision) -> KeptCheckReplayStatus {
    match decision.verdict {
        RuntimeVerdict::ConfirmedRegression => KeptCheckReplayStatus::ReintroducedRegression,
        RuntimeVerdict::PreExistingFailure => KeptCheckReplayStatus::StaleBaseline,
        RuntimeVerdict::StableEqual | RuntimeVerdict::StableChangeNoRegression => {
            KeptCheckReplayStatus::Passed
        }
        RuntimeVerdict::FlakyBase => KeptCheckReplayStatus::Inconclusive {
            reason: KeptCheckInconclusiveReason::FlakyBase,
        },
        RuntimeVerdict::FlakyHead => KeptCheckReplayStatus::Inconclusive {
            reason: KeptCheckInconclusiveReason::FlakyHead,
        },
        RuntimeVerdict::Inconclusive { reason } => KeptCheckReplayStatus::Inconclusive {
            reason: reason.into(),
        },
    }
}

/// Constructs a confirmed [`Finding`] when replaying `check` reproduces a regression on `HEAD`
/// independently of model discovery, linking back to the original PR and finding ID.
#[must_use]
pub fn build_reintroduced_finding(
    check: &KeptCheck,
    decision: &RuntimeDecision,
    snapshot_id: &SourceSnapshotId,
    manifest: &DiffManifest,
    evidence_ids: Vec<EvidenceId>,
) -> Finding {
    let anchor = matching_anchor(check, snapshot_id, manifest);
    let anchors = anchor.into_iter().collect::<Vec<_>>();
    let pr_label = check
        .source_change_number
        .map_or_else(String::new, |n| format!(" (from PR #{n})"));
    let violations: Vec<String> = decision
        .violated_expectations
        .iter()
        .map(|v| {
            format!(
                "[{}] {} (actual: {})",
                v.observation_id, v.description, v.actual
            )
        })
        .collect();
    let violation_summary = if violations.is_empty() {
        decision.stopping_reason.clone()
    } else {
        violations.join("; ")
    };
    let title = format!("Kept regression reintroduced{pr_label}: {}", check.title);
    let explanation = format!(
        "Replaying kept check `{}` (originally finding `{}`{} at `{}`) passed on DIFF_BASE ({} \
         round(s)) and reproducibly failed on HEAD ({} round(s)): {violation_summary}.",
        check.check_id,
        check.source_finding_id,
        pr_label,
        check.source_head_oid,
        decision.base_attempts,
        decision.head_attempts,
    );
    let fingerprint = canonical_sha256(&("kept_check", check.check_id, &check.dedup_key))
        .unwrap_or_else(|_| sha256(check.check_id.to_string().as_bytes()));
    let id = FindingId(derived_uuid(&[
        "kept_check_finding",
        &check.check_id.to_string(),
        manifest.head.hex(),
    ]));
    Finding {
        id,
        category: FindingCategory::Defect,
        severity: Severity::High,
        support: Support::ExecutedCounterexample,
        title,
        explanation,
        triggering_conditions: vec![format!(
            "scenario `{}` ({}) under profile `{}`",
            check.scenario.focused_test.name,
            check.scenario.focused_test.action,
            check.profile_name
        )],
        consequence: format!(
            "Violates kept invariant: {}",
            check.scenario.focused_test.invariant_statement
        ),
        anchors: anchors.clone(),
        evidence_ids,
        rule_id: None,
        obligation_ids: Vec::new(),
        suggested_action: format!(
            "Restore the behavior established by finding `{}`{} so kept check `{}` passes on HEAD.",
            check.source_finding_id, pr_label, check.check_id
        ),
        validation_expectation: format!(
            "Re-run kept check `{}` (`{}`) and confirm HEAD matches the passing DIFF_BASE expectation.",
            check.check_id, check.scenario.focused_test.name
        ),
        fingerprint,
        predecessor_finding_id: Some(check.source_finding_id),
        lifecycle: Lifecycle::Open,
        scope: check.scope_paths.join(", "),
        limitations: vec![format!(
            "CONFIRMED by kept-check multi-round replay ({}); original finding `{}`{}",
            check.check_id, check.source_finding_id, pr_label
        )],
        suggested_change: None,
        also: Vec::new(),
        proposed_by: Vec::new(),
        invariant: Some(InvariantLink {
            domain: check.scenario.focused_test.domain,
            invariant_statement: check.scenario.focused_test.invariant_statement.clone(),
            invariant_sources: Vec::new(),
            affected_changes: anchors,
            observable_mismatch: violation_summary,
            verification_kind: InvariantVerificationKind::ExecutedRegression,
            existing_tests: check.scenario.focused_test.target_tests.clone(),
            focused_test: Some(check.scenario.focused_test.clone()),
        }),
        kept_check: Some(KeptCheckOrigin {
            check_id: check.check_id,
            source_change_number: check.source_change_number,
            source_finding_id: check.source_finding_id,
            source_head_oid: check.source_head_oid.clone(),
            source_run_id: check.source_run_id,
            source_result_id: check.source_result_id,
        }),
    }
}

fn matching_anchor(
    check: &KeptCheck,
    snapshot_id: &SourceSnapshotId,
    manifest: &DiffManifest,
) -> Option<CodeRef> {
    for file in &manifest.files {
        let matched = [&file.new, &file.old].into_iter().flatten().any(|side| {
            check
                .scope_paths
                .iter()
                .any(|p| glob_match(p, side.path.as_str()))
        });
        if !matched {
            continue;
        }

        if let Some(new_side) = &file.new {
            let line = file.hunks.first().map_or(1, |h| h.new_start.max(1));
            return Some(CodeRef {
                snapshot_id: snapshot_id.clone(),
                side: SourceSide::Head,
                path: new_side.path.clone(),
                blob_oid: new_side.oid.clone(),
                start_line: line,
                end_line: line,
                content_sha256: sha256(new_side.path.as_str().as_bytes()),
            });
        }

        if let Some(old_side) = &file.old {
            let line = file.hunks.first().map_or(1, |h| h.old_start.max(1));
            return Some(CodeRef {
                snapshot_id: snapshot_id.clone(),
                side: SourceSide::DiffBase,
                path: old_side.path.clone(),
                blob_oid: old_side.oid.clone(),
                start_line: line,
                end_line: line,
                content_sha256: sha256(old_side.path.as_str().as_bytes()),
            });
        }
    }
    None
}
