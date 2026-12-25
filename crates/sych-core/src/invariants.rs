//! Bounded business-invariant review facts, settings, and linkage types.
//!
//! Tracks source-backed invariants across three prototype domains (`state_transition`,
//! `cache_consistency`, `idempotency`), links every candidate and finding to both
//! `invariant_sources` and `affected_changes`, separates confirmed regressions from
//! unverified hypotheses, and keeps repository code execution off by default.

#[cfg(test)]
mod tests;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::config::{Problems, ServerConfig};
use crate::error_contract::CallerSource;
use crate::{
    BindingKind, CodeRef, Completeness, Evidence, EvidenceBinding, EvidenceId, EvidenceKind,
    Language, Producer, RepoPath, SchemaVersion, SourceSnapshot, SourceSnapshotId, TestStatus,
    Timestamp, TrustClass, Validity, canonical_sha256, derived_uuid, neutralize_prose,
};

/// Prototype business-invariant review domains.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum InvariantDomain {
    StateTransition,
    CacheConsistency,
    Idempotency,
}

impl InvariantDomain {
    /// Stable lowercase identifier used in prompts, gaps, and reports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StateTransition => "state_transition",
            Self::CacheConsistency => "cache_consistency",
            Self::Idempotency => "idempotency",
        }
    }
}

/// How the business-invariant pass verifies candidates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InvariantVerifyMode {
    /// Default no-execution boundary: verify solely against static source spans and CI facts.
    #[default]
    StaticOnly,
    /// Correlate matched head-bound CI tests and optionally run existing tests via an approved
    /// isolated execution profile when server execution is enabled and the PR is not a fork.
    ExistingTests,
    /// Opt-in isolated focused functional test run via an admin-approved digest-pinned Docker
    /// profile (never executes model-written shell commands; refused when disabled or on forks).
    FocusedTest,
}

impl InvariantVerifyMode {
    /// Stable lowercase identifier for Markdown reports and diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StaticOnly => "static_only",
            Self::ExistingTests => "existing_tests",
            Self::FocusedTest => "focused_test",
        }
    }
}

/// Default attempt cap for the business-invariant pass when `invariants.max_attempts` is unset.
pub const DEFAULT_INVARIANT_MAX_ATTEMPTS: u32 = 4;
/// Default spend cap in micro-USD (`$0.10`) when `invariants.max_cost_micro_usd` is unset.
pub const DEFAULT_INVARIANT_MAX_COST_MICRO_USD: u64 = 100_000;
/// Default wall-clock timeout in seconds when `invariants.timeout_seconds` is unset.
pub const DEFAULT_INVARIANT_TIMEOUT_SECONDS: u32 = 120;

/// Repository settings under `invariants` in `.sych/config.yaml`.
/// Read strictly from the trusted target tip so a PR cannot disable or widen execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct InvariantSettings {
    pub enabled: bool,
    /// Prototype pass defaults to advisory (`false`).
    pub required: bool,
    pub domains: Vec<InvariantDomain>,
    /// Verification boundary; defaults to `static_only` (zero repository code execution).
    pub verify_mode: InvariantVerifyMode,
    /// Admin-approved profile in `sych.yaml` `execution.profiles` used when `verify_mode`
    /// opts into isolated test execution (`existing_tests` or `focused_test`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_profile: Option<String>,
    /// Maximum triggered invariant cases collected per review run.
    pub max_cases: u32,
    /// Maximum source-backed invariant references attached per case.
    pub max_sources_per_case: u32,
    /// Maximum existing test references correlated per case.
    pub max_tests_per_case: u32,
    /// Maximum lines per source span extracted for an invariant case.
    pub max_span_lines: u32,
    /// Optional explicit attempt cap for the business-invariant pass; defaults to
    /// [`DEFAULT_INVARIANT_MAX_ATTEMPTS`] at runtime and must stay within server ceilings when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
    /// Optional explicit spend cap in micro-USD for the business-invariant pass; defaults to
    /// [`DEFAULT_INVARIANT_MAX_COST_MICRO_USD`] at runtime and must stay within server ceilings when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_micro_usd: Option<u64>,
    /// Optional explicit wall-clock timeout in seconds for the business-invariant pass; defaults
    /// to [`DEFAULT_INVARIANT_TIMEOUT_SECONDS`] at runtime and must stay within server ceilings when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u32>,
}

impl InvariantSettings {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Effective attempt cap applied at runtime.
    #[must_use]
    pub const fn effective_max_attempts(&self) -> u32 {
        match self.max_attempts {
            Some(v) => v,
            None => DEFAULT_INVARIANT_MAX_ATTEMPTS,
        }
    }

    /// Effective micro-USD spend cap applied at runtime.
    #[must_use]
    pub const fn effective_max_cost_micro_usd(&self) -> u64 {
        match self.max_cost_micro_usd {
            Some(v) => v,
            None => DEFAULT_INVARIANT_MAX_COST_MICRO_USD,
        }
    }

    /// Effective wall-clock timeout in seconds applied at runtime.
    #[must_use]
    pub const fn effective_timeout_seconds(&self) -> u32 {
        match self.timeout_seconds {
            Some(v) => v,
            None => DEFAULT_INVARIANT_TIMEOUT_SECONDS,
        }
    }

    /// Validates numeric bounds and enforces server analysis budget ceilings for explicit overrides.
    pub(crate) fn validate(&self, server: &ServerConfig, p: &mut Problems<'_>) {
        if self.enabled {
            p.check(
                !self.domains.is_empty(),
                "invariants.domains",
                "must list at least one invariant domain when enabled",
            );
        }

        for (key, value) in [
            ("max_cases", self.max_cases),
            ("max_sources_per_case", self.max_sources_per_case),
            ("max_tests_per_case", self.max_tests_per_case),
            ("max_span_lines", self.max_span_lines),
        ] {
            p.check(value > 0, format!("invariants.{key}"), "must be at least 1");
        }

        if let Some(profile) = &self.verification_profile {
            p.check(
                !profile.trim().is_empty(),
                "invariants.verification_profile",
                "must be a non-empty execution profile name when set",
            );
        }

        let ceiling = &server.budgets.analysis;
        if let Some(attempts) = self.max_attempts {
            p.check(
                attempts > 0,
                "invariants.max_attempts",
                "must be at least 1",
            );
            if let Some(max_attempts) = ceiling.max_attempts {
                p.check(
                    attempts <= max_attempts,
                    "invariants.max_attempts",
                    &format!(
                        "exceeds server ceiling budgets.analysis.max_attempts = {max_attempts}"
                    ),
                );
            }
        }

        if let Some(cost) = self.max_cost_micro_usd {
            p.check(
                cost > 0,
                "invariants.max_cost_micro_usd",
                "must be at least 1 micro-USD when set",
            );
            if let Some(max_cost) = ceiling.max_cost_micro_usd {
                p.check(
                    cost <= max_cost.0,
                    "invariants.max_cost_micro_usd",
                    &format!(
                        "exceeds server ceiling budgets.analysis.max_cost_micro_usd = {}",
                        max_cost.0
                    ),
                );
            }
        }

        if let Some(secs) = self.timeout_seconds {
            p.check(secs > 0, "invariants.timeout_seconds", "must be at least 1");
            if let Some(max_secs) = ceiling.active_deadline_seconds {
                p.check(
                    secs <= max_secs,
                    "invariants.timeout_seconds",
                    &format!(
                        "exceeds server ceiling budgets.analysis.active_deadline_seconds = {max_secs}"
                    ),
                );
            }
        }
    }
}

impl Default for InvariantSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            required: false,
            domains: vec![
                InvariantDomain::StateTransition,
                InvariantDomain::CacheConsistency,
                InvariantDomain::Idempotency,
            ],
            verify_mode: InvariantVerifyMode::StaticOnly,
            verification_profile: None,
            max_cases: 6,
            max_sources_per_case: 6,
            max_tests_per_case: 4,
            max_span_lines: 120,
            max_attempts: None,
            max_cost_micro_usd: None,
            timeout_seconds: None,
        }
    }
}

/// Kind of repository source that establishes an expected business invariant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InvariantSourceKind {
    BaseFunction,
    StateDefinition,
    DocContract,
    SiblingOperation,
    CalleeContract,
    PolicyContract,
}

/// One repository-backed anchor establishing a business invariant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InvariantSourceRef {
    pub kind: InvariantSourceKind,
    pub code_ref: CodeRef,
    pub summary: String,
}

/// An existing repository test linked to a changed invariant case, optionally correlated
/// with a matched head-bound CI test outcome from `#288`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExistingTestRef {
    pub name: String,
    pub code_ref: CodeRef,
    pub source: CallerSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci_status: Option<TestStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci_job_url: Option<String>,
}

/// Bounded source-backed invariant evidence collected for one modified function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InvariantCase {
    pub domain: InvariantDomain,
    pub path: RepoPath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_path: Option<RepoPath>,
    pub language: Language,
    pub symbol: String,
    pub trigger_detail: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_change: Vec<CodeRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_function: Option<CodeRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_function: Option<CodeRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<InvariantSourceRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub existing_tests: Vec<ExistingTestRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limitations: Vec<String>,
}

impl InvariantCase {
    /// Whether this case touches `path` on either the head or diff-base side.
    #[must_use]
    pub fn touches(&self, path: &RepoPath) -> bool {
        &self.path == path || self.base_path.as_ref() == Some(path)
    }

    /// All source spans attached to this invariant case.
    pub fn code_refs(&self) -> impl Iterator<Item = &CodeRef> {
        self.affected_change
            .iter()
            .chain(&self.base_function)
            .chain(&self.head_function)
            .chain(self.sources.iter().map(|s| &s.code_ref))
            .chain(self.existing_tests.iter().map(|t| &t.code_ref))
    }
}

fn is_zero<T: Default + PartialEq>(n: &T) -> bool {
    *n == T::default()
}

/// Bounded business-invariant facts collected for a change review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InvariantFacts {
    pub schema_version: SchemaVersion,
    pub source_snapshot_id: SourceSnapshotId,
    #[serde(default)]
    pub verify_mode: InvariantVerifyMode,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub max_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_micro_usd: Option<u64>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub timeout_seconds: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cases: Vec<InvariantCase>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub truncated_cases: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limitations: Vec<String>,
}

impl InvariantFacts {
    #[must_use]
    pub fn evidence_id(&self) -> EvidenceId {
        EvidenceId(derived_uuid(&[
            "business_invariants",
            &self.source_snapshot_id.0.to_string(),
        ]))
    }

    /// Emits derived `EvidenceKind::Contract` bound to `head` and `target_tip`.
    pub fn to_evidence(
        &self,
        snapshot: &SourceSnapshot,
        observed_at: Timestamp,
    ) -> Result<Evidence, serde_json::Error> {
        let mut code_refs = Vec::new();
        for r in self.cases.iter().flat_map(InvariantCase::code_refs) {
            if !code_refs.contains(r) {
                code_refs.push(r.clone());
            }
        }
        let mut limitations = self.limitations.clone();
        for l in self.cases.iter().flat_map(|c| &c.limitations) {
            if !limitations.contains(l) {
                limitations.push(l.clone());
            }
        }
        Ok(Evidence {
            schema_version: SchemaVersion,
            id: self.evidence_id(),
            kind: EvidenceKind::Contract,
            source_snapshot_id: self.source_snapshot_id.clone(),
            producer: Producer {
                name: "sych-invariants".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                config_hash: None,
            },
            binding: EvidenceBinding {
                kind: BindingKind::Source,
                head_oid: Some(snapshot.head.clone()),
                target_tip_oid: Some(snapshot.target_tip.clone()),
                tested_oid: None,
                environment_id: None,
            },
            validity: Validity::Valid,
            completeness: Completeness::Partial,
            trust_class: TrustClass::DerivedLocal,
            artifact_sha256: canonical_sha256(self)?,
            code_refs,
            limitations,
            observed_at,
        })
    }
}

/// Structured, declarative description of a focused functional test for an invariant candidate.
/// Passed strictly as read-only JSON data to an admin-approved isolated profile, never as a shell
/// command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FocusedTestSpec {
    pub name: String,
    pub domain: InvariantDomain,
    pub invariant_statement: String,
    pub setup: String,
    pub action: String,
    pub expected_events: Vec<String>,
    #[serde(default)]
    pub target_tests: Vec<String>,
}

impl FocusedTestSpec {
    /// Returns a copy with all prose fields neutralized for portable reports.
    #[must_use]
    pub fn clean(&self) -> Self {
        Self {
            name: neutralize_prose(&self.name),
            domain: self.domain,
            invariant_statement: neutralize_prose(&self.invariant_statement),
            setup: neutralize_prose(&self.setup),
            action: neutralize_prose(&self.action),
            expected_events: self
                .expected_events
                .iter()
                .map(|e| neutralize_prose(e))
                .collect(),
            target_tests: self
                .target_tests
                .iter()
                .map(|t| neutralize_prose(t))
                .collect(),
        }
    }
}

/// Strict distinction between executed regressions, statically confirmed regressions, and
/// unverified hypotheses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InvariantVerificationKind {
    /// Confirmed by an isolated head-bound executed test counterexample.
    ExecutedRegression,
    /// Confirmed statically via concrete source trace linking invariant source and change.
    StaticRegression,
    /// Unconfirmed hypothesis; never reported as a confirmed regression.
    Hypothesis,
}

/// Source-backed linkage carried by business-invariant candidates, confirmed findings, and
/// portable report items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InvariantLink {
    pub domain: InvariantDomain,
    pub invariant_statement: String,
    /// Source anchors establishing the invariant (`DIFF_BASE`, type/enum, callee contract, doc).
    pub invariant_sources: Vec<CodeRef>,
    /// Source anchors on the reviewed change that break or threaten the invariant.
    pub affected_changes: Vec<CodeRef>,
    pub observable_mismatch: String,
    pub verification_kind: InvariantVerificationKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub existing_tests: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_test: Option<FocusedTestSpec>,
}

impl InvariantLink {
    /// Returns a copy with all prose fields neutralized for portable reports.
    #[must_use]
    pub fn clean(&self) -> Self {
        Self {
            domain: self.domain,
            invariant_statement: neutralize_prose(&self.invariant_statement),
            invariant_sources: self.invariant_sources.clone(),
            affected_changes: self.affected_changes.clone(),
            observable_mismatch: neutralize_prose(&self.observable_mismatch),
            verification_kind: self.verification_kind,
            existing_tests: self
                .existing_tests
                .iter()
                .map(|t| neutralize_prose(t))
                .collect(),
            focused_test: self.focused_test.as_ref().map(FocusedTestSpec::clean),
        }
    }
}
