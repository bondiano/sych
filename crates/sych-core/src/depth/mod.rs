//! Deterministic review-depth routing by branch, change risk and explicit budget.
//!
//! All repository routing policy lives under `review_depth` in `.sych/config.yaml` and is read
//! strictly from the trusted target tip: a change under review cannot downgrade its own depth,
//! lift an escalation rule or raise a server budget ceiling.

use std::fmt;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::config::Budget;
use crate::{MicroUsd, RiskLevel};

mod config;
mod resolve;
#[cfg(test)]
mod tests;

pub use config::{
    BranchDepthRule, BudgetExhaustedPolicy, EscalationRule, ModeBudgets, ReviewDepthSettings,
    VerificationFallbackPolicy,
};
pub use resolve::{
    DepthInput, DepthPlan, detect_change_classes, normalize_branch_name, resolve_depth,
};

/// Minimum model attempts required to run a full deeper verification pass (search/assess +
/// verification + expansion or risk audit).
pub const DEEP_MIN_ATTEMPTS: u32 = 3;

/// Review depth mode selected for a run.
///
/// Ordered from lightest to deepest so escalation is strictly monotonic (`max`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDepthMode {
    /// Fast static review: deterministic checks (security scan, syntax, pinned linters,
    /// deterministic `check:` rules, schema lint) and a single-pass bounded model review without
    /// LSP/SCIP indexing, expansion rounds, high-risk audit, deep model roles or execution.
    FastStatic,
    /// Full static, semantic (LSP/SCIP/error-contracts) and model review using base roles.
    Standard,
    /// Deeper verification: `Standard` plus `models.deep_roles` (when configured) and isolated
    /// execution verification profiles (when enabled and allowed for the head).
    DeepVerification,
}

impl ReviewDepthMode {
    /// Wire and YAML name of this mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FastStatic => "fast_static",
            Self::Standard => "standard",
            Self::DeepVerification => "deep_verification",
        }
    }
}

impl fmt::Display for ReviewDepthMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ReviewDepthMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "fast_static" => Ok(Self::FastStatic),
            "standard" => Ok(Self::Standard),
            "deep_verification" => Ok(Self::DeepVerification),
            other => Err(format!(
                "unknown review depth `{other}`; expected `fast_static`, `standard` or \
                 `deep_verification`"
            )),
        }
    }
}

/// Configured change classes that can escalate a review to a deeper mode.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ChangeClass {
    Migration,
    CiConfig,
    Infrastructure,
    Auth,
    DependencyOrBuild,
    PolicyChange,
    TestChange,
    Security,
    ErrorHandling,
    SideEffects,
    HighRiskRule,
}

impl ChangeClass {
    /// Wire and YAML name of this change class.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Migration => "migration",
            Self::CiConfig => "ci_config",
            Self::Infrastructure => "infrastructure",
            Self::Auth => "auth",
            Self::DependencyOrBuild => "dependency_or_build",
            Self::PolicyChange => "policy_change",
            Self::TestChange => "test_change",
            Self::Security => "security",
            Self::ErrorHandling => "error_handling",
            Self::SideEffects => "side_effects",
            Self::HighRiskRule => "high_risk_rule",
        }
    }
}

impl fmt::Display for ChangeClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Shared path-risk table used by both planner risk hints and depth-routing change-class detection.
pub(crate) const PATH_RISK_TABLE: &[(&[&str], RiskLevel, &str, ChangeClass)] = &[
    (
        &["**/migrations/**", "**/migrate/**", "**/*.sql"],
        RiskLevel::High,
        "MIGRATION",
        ChangeClass::Migration,
    ),
    (
        &[
            ".github/workflows/**",
            ".gitlab-ci.yml",
            "**/.gitlab-ci.yml",
        ],
        RiskLevel::High,
        "CI_CONFIG",
        ChangeClass::CiConfig,
    ),
    (
        &[
            "**/*.tf",
            "**/*.tfvars",
            "**/k8s/**",
            "**/helm/**",
            "**/charts/**",
        ],
        RiskLevel::High,
        "INFRASTRUCTURE",
        ChangeClass::Infrastructure,
    ),
    (
        &["**/auth/**", "**/*auth*", "**/*tenant*", "**/*permission*"],
        RiskLevel::High,
        "AUTH",
        ChangeClass::Auth,
    ),
    (
        &[
            "**/Cargo.toml",
            "**/Cargo.lock",
            "**/package.json",
            "**/*.lock",
            "**/go.mod",
            "**/go.sum",
            "**/Dockerfile",
            "**/build.rs",
        ],
        RiskLevel::Medium,
        "DEPENDENCY_OR_BUILD",
        ChangeClass::DependencyOrBuild,
    ),
    (
        &[
            "**/tests/**",
            "**/test/**",
            "**/*_test.*",
            "**/*.test.*",
            "**/*.spec.*",
        ],
        RiskLevel::Medium,
        "TEST_CHANGE",
        ChangeClass::TestChange,
    ),
    (
        &[".sych/**"],
        RiskLevel::Medium,
        "POLICY_CHANGE",
        ChangeClass::PolicyChange,
    ),
];

/// Explicit budget bounds attached to a routing rule, mode, or CLI override.
///
/// Repository and CLI budgets can only tighten server `budgets.analysis` ceilings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct RoutingBudget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_micro_usd: Option<MicroUsd>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens_per_request: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_deadline_seconds: Option<u32>,
}

impl RoutingBudget {
    /// Whether every field is unset.
    #[must_use]
    pub fn is_unset(&self) -> bool {
        *self == Self::default()
    }

    /// Captures the relevant caps from an effective server analysis [`Budget`].
    #[must_use]
    pub const fn from_budget(budget: &Budget) -> Self {
        Self {
            max_cost_micro_usd: budget.max_cost_micro_usd,
            max_attempts: budget.max_attempts,
            max_input_tokens: budget.max_input_tokens,
            max_output_tokens: budget.max_output_tokens,
            max_output_tokens_per_request: budget.max_output_tokens_per_request,
            active_deadline_seconds: budget.active_deadline_seconds,
        }
    }

    /// Replaces any field set on `override_with` while keeping unset fields from `self`.
    #[must_use]
    pub fn with_override(self, override_with: &Self) -> Self {
        Self {
            max_cost_micro_usd: override_with.max_cost_micro_usd.or(self.max_cost_micro_usd),
            max_attempts: override_with.max_attempts.or(self.max_attempts),
            max_input_tokens: override_with.max_input_tokens.or(self.max_input_tokens),
            max_output_tokens: override_with.max_output_tokens.or(self.max_output_tokens),
            max_output_tokens_per_request: override_with
                .max_output_tokens_per_request
                .or(self.max_output_tokens_per_request),
            active_deadline_seconds: override_with
                .active_deadline_seconds
                .or(self.active_deadline_seconds),
        }
    }

    /// Tightens every field to the minimum of `self` and `cap`.
    #[must_use]
    pub fn tighten(self, cap: &Self) -> Self {
        let min_u32 = |a: Option<u32>, b: Option<u32>| match (a, b) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (x, y) => x.or(y),
        };
        let min_cost = |a: Option<MicroUsd>, b: Option<MicroUsd>| match (a, b) {
            (Some(x), Some(y)) => Some(MicroUsd(x.0.min(y.0))),
            (x, y) => x.or(y),
        };
        Self {
            max_cost_micro_usd: min_cost(self.max_cost_micro_usd, cap.max_cost_micro_usd),
            max_attempts: min_u32(self.max_attempts, cap.max_attempts),
            max_input_tokens: min_u32(self.max_input_tokens, cap.max_input_tokens),
            max_output_tokens: min_u32(self.max_output_tokens, cap.max_output_tokens),
            max_output_tokens_per_request: min_u32(
                self.max_output_tokens_per_request,
                cap.max_output_tokens_per_request,
            ),
            active_deadline_seconds: min_u32(
                self.active_deadline_seconds,
                cap.active_deadline_seconds,
            ),
        }
    }

    /// Applies `self` strictly inside `server`, preserving `server.max_parallel_calls`.
    #[must_use]
    pub fn tighten_server(&self, server: &Budget) -> Budget {
        let clamped = Self::from_budget(server).tighten(self);
        let max_output_tokens_per_request = match (
            clamped.max_output_tokens_per_request,
            clamped.max_output_tokens,
        ) {
            (Some(req), Some(run)) => Some(req.min(run)),
            (req, _) => req,
        };
        Budget {
            max_cost_micro_usd: clamped.max_cost_micro_usd,
            max_attempts: clamped.max_attempts,
            max_input_tokens: clamped.max_input_tokens,
            max_output_tokens: clamped.max_output_tokens,
            max_output_tokens_per_request,
            max_parallel_calls: server.max_parallel_calls,
            active_deadline_seconds: clamped.active_deadline_seconds,
        }
    }
}

/// One check or pipeline stage skipped due to selected mode, budget exhaustion or verification
/// unavailability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkippedCheck {
    /// Stable check identifier (e.g. `execution_profiles`, `risk_audit`, `discovery_expansion`,
    /// `deep_roles`, `semantic_lsp`, `architecture_scip`, `execution:<profile>`, `model:<pass>`).
    pub check: String,
    /// Why this check was skipped.
    pub reason: String,
    /// True when skipping degraded the requested depth (fallback or budget exhaustion); false when
    /// intentionally omitted by a branch's configured `fast_static` policy.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub degraded: bool,
}

/// Durable depth-routing telemetry recorded on `ReviewResult`, `ReportView` and `Estimate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewRouting {
    /// Mode actually executed after branch matching, risk escalation, budget and availability checks.
    pub selected_mode: ReviewDepthMode,
    /// Requested mode before fallback or budget downgrade, when it differs from `selected_mode`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_mode: Option<ReviewDepthMode>,
    /// Human-readable rationale explaining how the mode was selected and any downgrade/fallback.
    pub reason: String,
    /// Normalized target branch name, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
    /// Normalized head/source branch name, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_branch: Option<String>,
    /// Matched rule pattern from `review_depth.branches`, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_branch_rule: Option<String>,
    /// Detected change risk classes for this change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_change_classes: Vec<ChangeClass>,
    /// True when change-risk escalation raised the depth above the branch default.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub escalated: bool,
    /// True when budget exhaustion downgraded or stopped part of the review.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub budget_exhausted: bool,
    /// True when deeper verification was unavailable and fell back to static analysis.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verification_fallback: bool,
    /// Effective analysis budget applied to this run (tightened inside server ceilings).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_budget: Option<RoutingBudget>,
    /// Concrete checks skipped due to mode selection, budget exhaustion or fallback.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_checks: Vec<SkippedCheck>,
}

impl ReviewRouting {
    /// Appends a skipped check if the same `(check, reason)` is not already recorded.
    pub fn push_skipped(
        &mut self,
        check: impl Into<String>,
        reason: impl Into<String>,
        degraded: bool,
    ) {
        let check = check.into();
        let reason = reason.into();
        if let Some(existing) = self
            .skipped_checks
            .iter_mut()
            .find(|s| s.check == check && s.reason == reason)
        {
            existing.degraded |= degraded;
            return;
        }

        self.skipped_checks.push(SkippedCheck {
            check,
            reason,
            degraded,
        });
    }
}
