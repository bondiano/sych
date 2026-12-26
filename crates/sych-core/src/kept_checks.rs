//! Persistent kept regression scenarios (`#362`): types, eligibility checks, canonical
//! deduplication, diff-scope selection, replay classification, and confirmed finding construction.

mod logic;
#[cfg(test)]
mod tests;

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::invariants::FocusedTestSpec;
use crate::runtime_decision::{
    ComparisonPolicy, InconclusiveReason, RuntimeDecision, RuntimeExpectation,
};
use crate::typed_checks::TypedCheckPlan;
use crate::{
    Evidence, EvidenceId, FindingId, KeptCheckId, Redactor, ResultId, RunId, SchemaVersion,
    Sha256Digest, Timestamp, neutralize_prose,
};

pub use logic::{
    build_reintroduced_finding, canonical_dedup_key, classify_replay_decision, eligibility,
    select_relevant_checks,
};

/// Lifecycle state of a persisted kept check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum KeptCheckState {
    Active,
    Retired,
}

impl KeptCheckState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "ACTIVE",
            Self::Retired => "RETIRED",
        }
    }

    #[must_use]
    pub fn parse_stored(raw: &str) -> Option<Self> {
        match raw {
            "ACTIVE" => Some(Self::Active),
            "RETIRED" => Some(Self::Retired),
            _ => None,
        }
    }
}

/// Self-contained declarative regression scenario stored strictly as data (never shell code).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeptScenario {
    pub schema_version: SchemaVersion,
    pub focused_test: FocusedTestSpec,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expectations: Vec<RuntimeExpectation>,
    #[serde(default)]
    pub policy: ComparisonPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    /// Optional closed typed-check plan attached when the originating profile uses `#369`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typed_checks: Option<TypedCheckPlan>,
}

/// Persisted kept regression check scoped strictly to one tenant, repository, and access scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeptCheck {
    pub schema_version: SchemaVersion,
    pub check_id: KeptCheckId,
    pub repository_id: i64,
    pub access_scope: String,
    pub dedup_key: Sha256Digest,
    pub state: KeptCheckState,
    pub title: String,
    pub profile_name: String,
    pub profile_image_digest: String,
    pub scenario: KeptScenario,
    pub scope_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_change_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_change_number: Option<u64>,
    pub source_head_oid: String,
    pub source_base_oid: String,
    pub source_run_id: RunId,
    pub source_result_id: ResultId,
    pub source_finding_id: FindingId,
    pub source_fingerprint: Sha256Digest,
    pub created_by: String,
    #[schemars(with = "crate::primitives::TimestampSchema")]
    pub created_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::primitives::TimestampSchema>")]
    pub retired_at: Option<Timestamp>,
}

/// Provenance attached to a [`crate::Finding`] emitted when replaying a kept regression scenario.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeptCheckOrigin {
    pub check_id: KeptCheckId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_change_number: Option<u64>,
    pub source_finding_id: FindingId,
    pub source_head_oid: String,
    pub source_run_id: RunId,
    pub source_result_id: ResultId,
}

impl KeptCheckOrigin {
    /// Returns a control-neutral copy safe for portable reports.
    #[must_use]
    pub fn clean(&self) -> Self {
        Self {
            check_id: self.check_id,
            source_change_number: self.source_change_number,
            source_finding_id: self.source_finding_id,
            source_head_oid: neutralize_prose(&self.source_head_oid),
            source_run_id: self.source_run_id,
            source_result_id: self.source_result_id,
        }
    }
}

/// Concrete reason a relevant kept check was not executed on a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum KeptCheckSkipReason {
    ForkRefused,
    ExecutionDisabled,
    ProfileRevoked,
    BudgetExhausted,
    UnrelatedScope,
    Cancelled,
    Superseded,
}

/// Concrete reason a kept check replay could not reach a definitive pass/regression/stale outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum KeptCheckInconclusiveReason {
    FlakyBase,
    FlakyHead,
    MissingRounds,
    ResetFailed,
    IncompatibleEnvironment,
    InfrastructureFailure,
    ParseFailed,
    BudgetExhausted,
    TimeLimitReached,
    Cancelled,
    Superseded,
    ComparisonGap,
}

impl From<InconclusiveReason> for KeptCheckInconclusiveReason {
    fn from(reason: InconclusiveReason) -> Self {
        match reason {
            InconclusiveReason::MissingRounds => Self::MissingRounds,
            InconclusiveReason::ResetFailed => Self::ResetFailed,
            InconclusiveReason::IncompatibleEnvironment => Self::IncompatibleEnvironment,
            InconclusiveReason::InfrastructureFailure => Self::InfrastructureFailure,
            InconclusiveReason::ParseFailed => Self::ParseFailed,
            InconclusiveReason::BudgetExhausted => Self::BudgetExhausted,
            InconclusiveReason::TimeLimitReached => Self::TimeLimitReached,
            InconclusiveReason::Cancelled => Self::Cancelled,
            InconclusiveReason::Superseded => Self::Superseded,
            InconclusiveReason::ComparisonGap => Self::ComparisonGap,
        }
    }
}

/// Terminal classification of replaying one kept check on a later pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum KeptCheckReplayStatus {
    /// Baseline and head passed the kept regression scenario.
    Passed,
    /// Stable passing baseline vs reproducibly failing head: regression was reintroduced.
    ReintroducedRegression,
    /// The baseline itself now fails the kept expectation; never reported as a new regression.
    StaleBaseline,
    /// Flaky, timed-out, reset-failed, cancelled, or otherwise non-definitive replay.
    Inconclusive { reason: KeptCheckInconclusiveReason },
    /// Replay did not launch due to execution controls, budget, or scope.
    Skipped { reason: KeptCheckSkipReason },
}

/// Outcome recorded on `ReviewResult.kept_check_results` and rendered in reports and summaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeptCheckReplayResult {
    pub check_id: KeptCheckId,
    pub title: String,
    pub status: KeptCheckReplayStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_change_number: Option<u64>,
    pub source_finding_id: FindingId,
    pub source_head_oid: String,
    pub source_run_id: RunId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<RuntimeDecision>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_ids: Vec<EvidenceId>,
    pub detail: String,
}

impl KeptCheckReplayResult {
    /// Returns a redacted, control-neutral copy safe for reports and summaries.
    #[must_use]
    pub fn clean(&self, redactor: &Redactor) -> Self {
        let clean_text = |s: &str| neutralize_prose(&redactor.redact(s));
        Self {
            check_id: self.check_id,
            title: clean_text(&self.title),
            status: self.status,
            source_change_number: self.source_change_number,
            source_finding_id: self.source_finding_id,
            source_head_oid: clean_text(&self.source_head_oid),
            source_run_id: self.source_run_id,
            decision: self.decision.as_ref().map(|d| d.clean(redactor)),
            evidence_ids: self.evidence_ids.clone(),
            detail: clean_text(&self.detail),
        }
    }
}

/// Why a finding cannot be saved as a persistent kept regression check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeepRefusalReason {
    NotExecutedRegression,
    MissingFocusedTest,
    UnreproducedCounterexample,
    MissingProfile,
    InvalidScope,
}

impl fmt::Display for KeepRefusalReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotExecutedRegression => f.write_str(
                "only confirmed executed regressions with ExecutedCounterexample support can be kept",
            ),
            Self::MissingFocusedTest => {
                f.write_str("finding has no declarative FocusedTestSpec scenario to replay")
            }
            Self::UnreproducedCounterexample => f.write_str(
                "finding lacks a reproducible passing-baseline vs failing-head counterexample",
            ),
            Self::MissingProfile => {
                f.write_str("no approved execution profile identity is bound to this counterexample")
            }
            Self::InvalidScope => {
                f.write_str("finding has no valid repository scope paths for future replay matching")
            }
        }
    }
}

/// Validated data extracted from an eligible finding before persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EligibleKeptScenario {
    pub title: String,
    pub profile_name: String,
    pub profile_image_digest: String,
    pub scenario: KeptScenario,
    pub scope_paths: Vec<String>,
    pub dedup_key: Sha256Digest,
}

/// Optional profile and expectation overrides from the originating execution configuration.
pub struct EligibilityContext<'a> {
    pub decision: Option<&'a RuntimeDecision>,
    pub evidence: &'a [Evidence],
    pub expectations: &'a [RuntimeExpectation],
    pub policy: Option<&'a ComparisonPolicy>,
    pub fallback_profile: Option<(&'a str, &'a str)>,
    pub fallback_seed: Option<&'a str>,
    pub typed_checks: Option<&'a TypedCheckPlan>,
}
