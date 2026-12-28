//! Repository-level tracking of confirmed open defects and rule violations across merged pull
//! requests and subsequent verification on open PRs, merged PRs, and tracked-branch project
//! reviews (`#365`).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::architecture::Check;
use crate::db_schema::rules::lookup;
use crate::db_schema::{EXPIRED_EXCLUSION_RULE, STALE_EXCLUSION_RULE};
use crate::lineage::{Decision as LineageDecision, Prior, decide};
use crate::project_history::{
    Comparability, ComparabilitySubject, RunCoverage, check_comparability,
};
use crate::scan::{HIDDEN_TEXT, SECRET, SUPPLY_CHAIN};
use crate::{
    Applicability, DiffManifest, Finding, FindingCategory, Lifecycle, ObligationStatus,
    ReviewResult, RunFacts,
};

/// Lifecycle state of a repository-level tracked finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TrackedFindingState {
    Open,
    Resolved,
    Obsolete,
    AcceptedRisk,
}

impl TrackedFindingState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "OPEN",
            Self::Resolved => "RESOLVED",
            Self::Obsolete => "OBSOLETE",
            Self::AcceptedRisk => "ACCEPTED_RISK",
        }
    }

    pub fn parse_stored(raw: &str) -> Option<Self> {
        match raw {
            "OPEN" => Some(Self::Open),
            "RESOLVED" => Some(Self::Resolved),
            "OBSOLETE" => Some(Self::Obsolete),
            "ACCEPTED_RISK" => Some(Self::AcceptedRisk),
            _ => None,
        }
    }
}

/// Structured outcome of the most recent reconciliation check on a tracked finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TrackedCheckOutcome {
    Confirmed,
    StillOpen,
    ProposedFix,
    UnrelatedChange,
    PartialReview,
    AmbiguousRename,
    MissingCheck,
    IncompatibleRuleVersion,
    Resolved,
    Obsolete,
    AcceptedRisk,
}

impl TrackedCheckOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "CONFIRMED",
            Self::StillOpen => "STILL_OPEN",
            Self::ProposedFix => "PROPOSED_FIX",
            Self::UnrelatedChange => "UNRELATED_CHANGE",
            Self::PartialReview => "PARTIAL_REVIEW",
            Self::AmbiguousRename => "AMBIGUOUS_RENAME",
            Self::MissingCheck => "MISSING_CHECK",
            Self::IncompatibleRuleVersion => "INCOMPATIBLE_RULE_VERSION",
            Self::Resolved => "RESOLVED",
            Self::Obsolete => "OBSOLETE",
            Self::AcceptedRisk => "ACCEPTED_RISK",
        }
    }

    pub fn parse_stored(raw: &str) -> Option<Self> {
        match raw {
            "CONFIRMED" => Some(Self::Confirmed),
            "STILL_OPEN" => Some(Self::StillOpen),
            "PROPOSED_FIX" => Some(Self::ProposedFix),
            "UNRELATED_CHANGE" => Some(Self::UnrelatedChange),
            "PARTIAL_REVIEW" => Some(Self::PartialReview),
            "AMBIGUOUS_RENAME" => Some(Self::AmbiguousRename),
            "MISSING_CHECK" => Some(Self::MissingCheck),
            "INCOMPATIBLE_RULE_VERSION" => Some(Self::IncompatibleRuleVersion),
            "RESOLVED" => Some(Self::Resolved),
            "OBSOLETE" => Some(Self::Obsolete),
            "ACCEPTED_RISK" => Some(Self::AcceptedRisk),
            _ => None,
        }
    }
}

/// Append-only observation event kind recorded on a tracked finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TrackedObservationKind {
    MergedOpen,
    ReobservedMerged,
    CheckedOpen,
    ProposedFix,
    Resolved,
    Obsolete,
    AcceptedRisk,
}

impl TrackedObservationKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MergedOpen => "MERGED_OPEN",
            Self::ReobservedMerged => "REOBSERVED_MERGED",
            Self::CheckedOpen => "CHECKED_OPEN",
            Self::ProposedFix => "PROPOSED_FIX",
            Self::Resolved => "RESOLVED",
            Self::Obsolete => "OBSOLETE",
            Self::AcceptedRisk => "ACCEPTED_RISK",
        }
    }

    pub fn parse_stored(raw: &str) -> Option<Self> {
        match raw {
            "MERGED_OPEN" => Some(Self::MergedOpen),
            "REOBSERVED_MERGED" => Some(Self::ReobservedMerged),
            "CHECKED_OPEN" => Some(Self::CheckedOpen),
            "PROPOSED_FIX" => Some(Self::ProposedFix),
            "RESOLVED" => Some(Self::Resolved),
            "OBSOLETE" => Some(Self::Obsolete),
            "ACCEPTED_RISK" => Some(Self::AcceptedRisk),
            _ => None,
        }
    }
}

/// Origin of a tracked-finding observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TrackedSourceKind {
    MergedPr,
    OpenPr,
    ProjectReview,
    RiskAcceptance,
}

impl TrackedSourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MergedPr => "MERGED_PR",
            Self::OpenPr => "OPEN_PR",
            Self::ProjectReview => "PROJECT_REVIEW",
            Self::RiskAcceptance => "RISK_ACCEPTANCE",
        }
    }

    pub fn parse_stored(raw: &str) -> Option<Self> {
        match raw {
            "MERGED_PR" => Some(Self::MergedPr),
            "OPEN_PR" => Some(Self::OpenPr),
            "PROJECT_REVIEW" => Some(Self::ProjectReview),
            "RISK_ACCEPTANCE" => Some(Self::RiskAcceptance),
            _ => None,
        }
    }
}

/// An existing `OPEN` repository tracked finding evaluated against a later change or project
/// review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedPrior {
    pub id: i64,
    pub fingerprint: String,
    pub category: FindingCategory,
    pub rule_id: Option<String>,
    pub rule_version: Option<u32>,
    pub path: Option<String>,
    pub proposed_fix_change_id: Option<i64>,
}

/// Conservative reconciliation outcome for one open tracked finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackedDecision {
    /// Still open; `outcome` and `reason` explain why it was not closed.
    StillOpen {
        outcome: TrackedCheckOutcome,
        reason: String,
    },
    /// Provisional fix observed on an open PR; must not settle the repository record yet.
    ProposedFix {
        basis: String,
        evidence: Vec<String>,
    },
    /// Comparable evidence on the tracked branch confirms the defect is fixed.
    Resolved {
        basis: String,
        evidence: Vec<String>,
    },
    /// The anchored code was deleted from the tracked branch (distinct from a verified fix).
    Obsolete { basis: String },
}

/// Whether a finding from a merged PR is eligible to create repository debt: only confirmed open
/// `DEFECT` or `RULE_VIOLATION` findings (never dismissed, never nit/improvement, never
/// unresolved candidates).
#[must_use]
pub fn eligible_for_tracking(finding: &Finding, per_pr_state: &str) -> bool {
    per_pr_state == "OPEN"
        && finding.lifecycle == Lifecycle::Open
        && matches!(
            finding.category,
            FindingCategory::Defect | FindingCategory::RuleViolation
        )
}

/// Whether the reviewed revision matches the merged PR head commit. An unreviewed merge revision
/// must never inherit a confirmed status.
#[must_use]
pub fn merged_revision_matches(reviewed_head_sha: &str, merged_head_sha: &str) -> bool {
    fn normalize(raw: &str) -> &str {
        let trimmed = raw.trim();
        trimmed
            .strip_prefix("sha1:")
            .or_else(|| trimmed.strip_prefix("sha256:"))
            .unwrap_or(trimmed)
    }

    let reviewed = normalize(reviewed_head_sha);
    let merged = normalize(merged_head_sha);
    !reviewed.is_empty() && !merged.is_empty() && reviewed.eq_ignore_ascii_case(merged)
}

fn is_builtin_rule(rule: &str) -> bool {
    matches!(
        rule,
        SECRET | HIDDEN_TEXT | SUPPLY_CHAIN | STALE_EXCLUSION_RULE | EXPIRED_EXCLUSION_RULE
    ) || lookup(rule).is_some()
        || rule
            .strip_prefix("ARCH-")
            .is_some_and(|rest| Check::parse(&rest.to_ascii_lowercase()).is_some())
}

fn check_rule_version(
    prior: &TrackedPrior,
    current_versions: &BTreeMap<String, u32>,
    result: &ReviewResult,
) -> Option<(TrackedCheckOutcome, String)> {
    let rule = prior.rule_id.as_deref()?;
    if is_builtin_rule(rule) {
        return None;
    }

    let current_version = current_versions.get(rule).copied().or_else(|| {
        result
            .obligations
            .iter()
            .find(|o| o.rule_id == rule)
            .map(|o| o.rule_version)
    });
    match (prior.rule_version, current_version) {
        (Some(prev), Some(curr)) if prev != curr => Some((
            TrackedCheckOutcome::IncompatibleRuleVersion,
            format!("rule {rule} version changed from v{prev} to v{curr}"),
        )),
        (Some(_), Some(_)) | (None, None) => None,
        (None, Some(curr)) => Some((
            TrackedCheckOutcome::IncompatibleRuleVersion,
            format!(
                "original finding has no recorded rule version; cannot compare with {rule} v{curr}"
            ),
        )),
        (Some(prev), None) => {
            let evaluated = result
                .obligations
                .iter()
                .any(|o| o.rule_id == rule && o.applicability == Applicability::Applies);
            if evaluated {
                Some((
                    TrackedCheckOutcome::IncompatibleRuleVersion,
                    format!(
                        "rule {rule} v{prev} cannot be verified because the run recorded no rule version"
                    ),
                ))
            } else {
                Some((
                    TrackedCheckOutcome::MissingCheck,
                    format!("rule {rule} v{prev} was not evaluated in this run"),
                ))
            }
        }
    }
}

fn manifest_touches(manifest: &DiffManifest, path: &str) -> bool {
    manifest.files.iter().any(|f| {
        f.old.as_ref().is_some_and(|o| o.path.as_str() == path)
            || f.new.as_ref().is_some_and(|n| n.path.as_str() == path)
    })
}

fn classify_lineage_open_reason(reason: &str) -> TrackedCheckOutcome {
    let lower = reason.to_ascii_lowercase();
    if lower.contains("partially") {
        TrackedCheckOutcome::PartialReview
    } else if lower.contains("renamed") || lower.contains("moved") {
        TrackedCheckOutcome::AmbiguousRename
    } else if lower.contains("did not run")
        || lower.contains("unavailable")
        || lower.contains("skipped")
        || lower.contains("not evaluated")
        || lower.contains("not scanned")
        || lower.contains("could not evaluate")
    {
        TrackedCheckOutcome::MissingCheck
    } else if lower.contains("did not change") || lower.contains("not reviewed again") {
        TrackedCheckOutcome::UnrelatedChange
    } else {
        TrackedCheckOutcome::StillOpen
    }
}

fn classify_project_gap_reason(reason: &str) -> TrackedCheckOutcome {
    let lower = reason.to_ascii_lowercase();
    if lower.contains("partial") || lower.contains("stopped before") {
        TrackedCheckOutcome::PartialReview
    } else if lower.contains("--path filter") || lower.contains("different --path") {
        TrackedCheckOutcome::UnrelatedChange
    } else {
        TrackedCheckOutcome::MissingCheck
    }
}

/// Evaluates every open tracked finding against a PR review (`open_pr` or `merged_pr`).
#[must_use]
pub fn reconcile_pr(
    priors: &[TrackedPrior],
    result: &ReviewResult,
    manifest: &DiffManifest,
    facts: &RunFacts,
    rule_versions: &BTreeMap<String, u32>,
    merged: bool,
) -> Vec<(i64, TrackedDecision)> {
    priors
        .iter()
        .map(|prior| {
            (
                prior.id,
                reconcile_one_pr(prior, result, manifest, facts, rule_versions, merged),
            )
        })
        .collect()
}

fn reconcile_one_pr(
    prior: &TrackedPrior,
    result: &ReviewResult,
    manifest: &DiffManifest,
    facts: &RunFacts,
    rule_versions: &BTreeMap<String, u32>,
    merged: bool,
) -> TrackedDecision {
    if result
        .findings
        .iter()
        .any(|f| f.lifecycle == Lifecycle::Open && f.fingerprint.to_string() == prior.fingerprint)
    {
        return TrackedDecision::StillOpen {
            outcome: TrackedCheckOutcome::StillOpen,
            reason: "defect is still reported on this revision".into(),
        };
    }

    if let Some((outcome, reason)) = check_rule_version(prior, rule_versions, result) {
        return TrackedDecision::StillOpen { outcome, reason };
    }

    if let Some(path) = prior.path.as_deref()
        && !manifest_touches(manifest, path)
    {
        return TrackedDecision::StillOpen {
            outcome: TrackedCheckOutcome::UnrelatedChange,
            reason: format!("change did not touch {path}"),
        };
    }

    let lineage_prior = Prior {
        fingerprint: prior.fingerprint.clone(),
        category: prior.category,
        rule_id: prior.rule_id.clone(),
        path: prior.path.clone(),
    };
    let decision = decide(&[lineage_prior], result, manifest, facts)
        .into_iter()
        .next()
        .map_or(
            LineageDecision::Open {
                reason: "no lineage decision".into(),
            },
            |(_, d)| d,
        );

    match decision {
        LineageDecision::Matched => TrackedDecision::StillOpen {
            outcome: TrackedCheckOutcome::StillOpen,
            reason: "defect is still reported on this revision".into(),
        },
        LineageDecision::Continued { successor } => TrackedDecision::StillOpen {
            outcome: TrackedCheckOutcome::AmbiguousRename,
            reason: format!("renamed or moved and continued as {successor}; defect remains open"),
        },
        LineageDecision::Obsolete { basis } => {
            if merged {
                TrackedDecision::Obsolete { basis }
            } else {
                TrackedDecision::ProposedFix {
                    basis: format!("provisional: {basis}"),
                    evidence: Vec::new(),
                }
            }
        }
        LineageDecision::Resolved { basis, evidence } => {
            if prior.rule_id.is_none() && result.provenance.model_adapters.is_empty() {
                return TrackedDecision::StillOpen {
                    outcome: TrackedCheckOutcome::MissingCheck,
                    reason: "model review did not run to verify the fix".into(),
                };
            }

            if merged {
                TrackedDecision::Resolved { basis, evidence }
            } else {
                TrackedDecision::ProposedFix { basis, evidence }
            }
        }
        LineageDecision::Open { reason } => TrackedDecision::StillOpen {
            outcome: classify_lineage_open_reason(&reason),
            reason,
        },
    }
}

/// Evaluates every open tracked finding against a completed project review of the tracked branch.
#[must_use]
pub fn reconcile_project_review(
    priors: &[TrackedPrior],
    run: &RunCoverage<'_>,
    rule_versions: &BTreeMap<String, u32>,
) -> Vec<(i64, TrackedDecision)> {
    priors
        .iter()
        .map(|prior| (prior.id, reconcile_one_project(prior, run, rule_versions)))
        .collect()
}

fn reconcile_one_project(
    prior: &TrackedPrior,
    run: &RunCoverage<'_>,
    rule_versions: &BTreeMap<String, u32>,
) -> TrackedDecision {
    if run
        .result
        .findings
        .iter()
        .any(|f| f.lifecycle == Lifecycle::Open && f.fingerprint.to_string() == prior.fingerprint)
    {
        return TrackedDecision::StillOpen {
            outcome: TrackedCheckOutcome::StillOpen,
            reason: "defect is still reported by project review".into(),
        };
    }

    if let Some((outcome, reason)) = check_rule_version(prior, rule_versions, run.result) {
        return TrackedDecision::StillOpen { outcome, reason };
    }

    let subject = ComparabilitySubject {
        path: prior.path.as_deref(),
        rule_id: prior.rule_id.as_deref(),
        category: prior.category,
        lint_tool: None,
    };
    let file_present = match check_comparability(run, &subject) {
        Comparability::Comparable { file_present } => file_present,
        Comparability::NotComparable { reason } => {
            return TrackedDecision::StillOpen {
                outcome: classify_project_gap_reason(&reason),
                reason,
            };
        }
    };

    if !file_present && let Some(path) = prior.path.as_deref() {
        return TrackedDecision::Obsolete {
            basis: format!("{path} is no longer present on the tracked branch in project review"),
        };
    }

    if let Some(rule) = prior.rule_id.as_deref()
        && !is_builtin_rule(rule)
    {
        let checked: Vec<_> = run
            .result
            .obligations
            .iter()
            .filter(|o| o.rule_id == rule && o.applicability == Applicability::Applies)
            .collect();
        if checked.is_empty() {
            return TrackedDecision::StillOpen {
                outcome: TrackedCheckOutcome::MissingCheck,
                reason: format!("rule {rule} was not evaluated by project review"),
            };
        }

        if checked
            .iter()
            .all(|o| o.status == ObligationStatus::Supported)
        {
            let evidence = checked
                .iter()
                .flat_map(|o| o.evidence_ids.iter().map(ToString::to_string))
                .collect();
            return TrackedDecision::Resolved {
                basis: format!("{rule} assessed SUPPORTED by project review"),
                evidence,
            };
        }

        return TrackedDecision::StillOpen {
            outcome: TrackedCheckOutcome::StillOpen,
            reason: format!("rule {rule} is still not supported in project review"),
        };
    }

    let mut evidence = Vec::new();
    if let Some(rule) = prior.rule_id.as_deref()
        && let Some(facts) = run.facts
    {
        if rule.starts_with("ARCH-") {
            evidence.extend(
                facts
                    .architecture
                    .iter()
                    .map(|a| a.evidence_id().to_string()),
            );
        } else if rule.starts_with("DB-") {
            evidence.extend(facts.db_schema.iter().map(|d| d.evidence_id().to_string()));
        }
    }

    TrackedDecision::Resolved {
        basis: "comparable project review of the tracked branch found no remaining defect".into(),
        evidence,
    }
}

#[cfg(test)]
mod tests;
