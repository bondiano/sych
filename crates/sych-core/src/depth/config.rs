//! Repository `review_depth` configuration types and server-ceiling validation.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{ChangeClass, ReviewDepthMode, RoutingBudget};
use crate::config::{Budget, Problems, ServerConfig};
use crate::{MicroUsd, glob_match};

/// Optional per-mode budgets under `review_depth.budgets`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ModeBudgets {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_static: Option<RoutingBudget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standard: Option<RoutingBudget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deep_verification: Option<RoutingBudget>,
}

impl ModeBudgets {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fast_static.is_none() && self.standard.is_none() && self.deep_verification.is_none()
    }

    #[must_use]
    pub const fn for_mode(&self, mode: ReviewDepthMode) -> Option<&RoutingBudget> {
        match mode {
            ReviewDepthMode::FastStatic => self.fast_static.as_ref(),
            ReviewDepthMode::Standard => self.standard.as_ref(),
            ReviewDepthMode::DeepVerification => self.deep_verification.as_ref(),
        }
    }
}

/// One per-branch default rule under `review_depth.branches` (first match wins).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BranchDepthRule {
    /// Globs matched against the normalized target branch (e.g. `main`, `release/**`).
    #[serde(rename = "match", default, skip_serializing_if = "Vec::is_empty")]
    pub target_match: Vec<String>,
    /// Optional globs matched against the normalized head/source branch (e.g. `hotfix/**`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub head_match: Vec<String>,
    pub mode: ReviewDepthMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<RoutingBudget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl BranchDepthRule {
    pub(super) fn matches(&self, target: Option<&str>, head: Option<&str>) -> Option<String> {
        let target_matched = if self.target_match.is_empty() {
            None
        } else {
            let branch = target?;
            let pat = self
                .target_match
                .iter()
                .find(|pat| glob_match(pat, branch))?;
            Some(pat.as_str())
        };
        let head_matched = if self.head_match.is_empty() {
            None
        } else {
            let branch = head?;
            let pat = self.head_match.iter().find(|pat| glob_match(pat, branch))?;
            Some(pat.as_str())
        };
        match (target_matched, head_matched) {
            (Some(t), Some(h)) => Some(format!("target:{t}, head:{h}")),
            (Some(t), None) => Some(t.to_owned()),
            (None, Some(h)) => Some(format!("head:{h}")),
            (None, None) => None,
        }
    }
}

/// One change-risk escalation rule under `review_depth.escalate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EscalationRule {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub change_classes: Vec<ChangeClass>,
    /// Additional repository-relative path globs that trigger this escalation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Escalate when the change touches at least this many files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_changed_files: Option<u32>,
    /// Escalate when the change adds or removes at least this many lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_changed_lines: Option<u32>,
    pub to: ReviewDepthMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<RoutingBudget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Fallback policy when `deep_verification` is requested but execution verification is unavailable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VerificationFallbackPolicy {
    /// Fall back to `standard` static + semantic + model review (keeps `risk_audit` and LSP/SCIP).
    #[default]
    FallbackStatic,
    /// Fall back directly to `fast_static`.
    FallbackFastStatic,
}

impl VerificationFallbackPolicy {
    /// The fallback target mode.
    #[must_use]
    pub const fn fallback_mode(self) -> ReviewDepthMode {
        match self {
            Self::FallbackStatic => ReviewDepthMode::Standard,
            Self::FallbackFastStatic => ReviewDepthMode::FastStatic,
        }
    }
}

/// Policy when the explicit or remaining budget cannot cover the requested depth.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BudgetExhaustedPolicy {
    /// Downgrade to `fast_static` with explicit `BUDGET_EXHAUSTED` gap and `skipped_checks`.
    #[default]
    Downgrade,
    /// Keep the selected mode and enforce the tight budget in the ledger mid-run.
    EnforceCap,
}

/// Repository routing settings under `review_depth` in `.sych/config.yaml`.
///
/// Omitted from the serialized policy snapshot while at its default so existing configs keep
/// their `PolicySnapshotId`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ReviewDepthSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_mode: Option<ReviewDepthMode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<BranchDepthRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub escalate: Vec<EscalationRule>,
    /// Global explicit budget ceiling for routed reviews; tightened inside `budgets.analysis`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<RoutingBudget>,
    #[serde(default, skip_serializing_if = "ModeBudgets::is_empty")]
    pub budgets: ModeBudgets,
    /// Minimum remaining money required to attempt `deep_verification` before downgrading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_verification_budget_micro_usd: Option<MicroUsd>,
    /// Server-approved execution profile names to run in `deep_verification` (empty = all allowed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verification_profiles: Vec<String>,
    #[serde(default, skip_serializing_if = "is_default_fallback")]
    pub on_verification_unavailable: VerificationFallbackPolicy,
    #[serde(default, skip_serializing_if = "is_default_budget_policy")]
    pub on_budget_exhausted: BudgetExhaustedPolicy,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's `skip_serializing_if` passes a reference
fn is_default_fallback(v: &VerificationFallbackPolicy) -> bool {
    *v == VerificationFallbackPolicy::default()
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's `skip_serializing_if` passes a reference
fn is_default_budget_policy(v: &BudgetExhaustedPolicy) -> bool {
    *v == BudgetExhaustedPolicy::default()
}

impl ReviewDepthSettings {
    /// Whether no routing configuration has been set.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Validates routing settings against server budget ceilings.
    pub(crate) fn validate(&self, server: &ServerConfig, p: &mut Problems<'_>) {
        let analysis = &server.budgets.analysis;
        if let Some(budget) = &self.budget {
            validate_budget("review_depth.budget", budget, analysis, p);
        }

        for (name, budget) in [
            ("fast_static", self.budgets.fast_static.as_ref()),
            ("standard", self.budgets.standard.as_ref()),
            ("deep_verification", self.budgets.deep_verification.as_ref()),
        ] {
            if let Some(budget) = budget {
                validate_budget(&format!("review_depth.budgets.{name}"), budget, analysis, p);
            }
        }
        if let Some(floor) = self.min_verification_budget_micro_usd {
            p.check(
                floor.0 > 0,
                "review_depth.min_verification_budget_micro_usd",
                "must be greater than zero",
            );
        }

        for (i, rule) in self.branches.iter().enumerate() {
            let prefix = format!("review_depth.branches[{i}]");
            p.check(
                !rule.target_match.is_empty() || !rule.head_match.is_empty(),
                &prefix,
                "needs at least one `match` or `head_match` branch pattern",
            );
            for (j, pat) in rule.target_match.iter().enumerate() {
                p.check(
                    !pat.trim().is_empty(),
                    format!("{prefix}.match[{j}]"),
                    "branch pattern must not be empty",
                );
            }
            for (j, pat) in rule.head_match.iter().enumerate() {
                p.check(
                    !pat.trim().is_empty(),
                    format!("{prefix}.head_match[{j}]"),
                    "branch pattern must not be empty",
                );
            }
            if let Some(budget) = &rule.budget {
                validate_budget(&format!("{prefix}.budget"), budget, analysis, p);
            }
        }
        for (i, rule) in self.escalate.iter().enumerate() {
            let prefix = format!("review_depth.escalate[{i}]");
            p.check(
                !rule.change_classes.is_empty()
                    || !rule.paths.is_empty()
                    || rule.min_changed_files.is_some()
                    || rule.min_changed_lines.is_some(),
                &prefix,
                "needs at least one trigger (`change_classes`, `paths`, `min_changed_files` or \
                 `min_changed_lines`)",
            );
            for (j, pat) in rule.paths.iter().enumerate() {
                p.check(
                    !pat.trim().is_empty(),
                    format!("{prefix}.paths[{j}]"),
                    "path pattern must not be empty",
                );
            }
            if let Some(files) = rule.min_changed_files {
                p.check(
                    files > 0,
                    format!("{prefix}.min_changed_files"),
                    "must be greater than zero",
                );
            }

            if let Some(lines) = rule.min_changed_lines {
                p.check(
                    lines > 0,
                    format!("{prefix}.min_changed_lines"),
                    "must be greater than zero",
                );
            }

            if let Some(budget) = &rule.budget {
                validate_budget(&format!("{prefix}.budget"), budget, analysis, p);
            }
        }
        for (i, name) in self.verification_profiles.iter().enumerate() {
            p.check(
                !name.trim().is_empty(),
                format!("review_depth.verification_profiles[{i}]"),
                "profile name must not be empty",
            );
        }
    }
}

fn validate_budget(prefix: &str, budget: &RoutingBudget, server: &Budget, p: &mut Problems<'_>) {
    if let Some(cost) = budget.max_cost_micro_usd {
        p.check(
            cost.0 > 0,
            format!("{prefix}.max_cost_micro_usd"),
            "must be greater than zero",
        );
        if let Some(ceiling) = server.max_cost_micro_usd {
            p.check(
                cost <= ceiling,
                format!("{prefix}.max_cost_micro_usd"),
                &format!(
                    "exceeds server ceiling budgets.analysis.max_cost_micro_usd = {}",
                    ceiling.0
                ),
            );
        }
    }

    for (field, value, ceiling) in [
        ("max_attempts", budget.max_attempts, server.max_attempts),
        (
            "max_input_tokens",
            budget.max_input_tokens,
            server.max_input_tokens,
        ),
        (
            "max_output_tokens",
            budget.max_output_tokens,
            server.max_output_tokens,
        ),
        (
            "max_output_tokens_per_request",
            budget.max_output_tokens_per_request,
            server.max_output_tokens_per_request,
        ),
        (
            "active_deadline_seconds",
            budget.active_deadline_seconds,
            server.active_deadline_seconds,
        ),
    ] {
        if let Some(v) = value {
            p.check(
                v > 0,
                format!("{prefix}.{field}"),
                "must be greater than zero",
            );
            if let Some(cap) = ceiling {
                p.check(
                    v <= cap,
                    format!("{prefix}.{field}"),
                    &format!("exceeds server ceiling budgets.analysis.{field} = {cap}"),
                );
            }
        }
    }

    let fits = budget
        .max_output_tokens_per_request
        .zip(budget.max_output_tokens)
        .is_none_or(|(req, run)| req <= run);
    p.check(
        fits,
        format!("{prefix}.max_output_tokens_per_request"),
        "exceeds max_output_tokens",
    );
}
