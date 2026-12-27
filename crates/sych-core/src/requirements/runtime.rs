//! Advisory per-criterion runtime verification outcome types attached to `#363` rows by `#370`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{EvidenceId, Redactor, Sha256Digest, neutralize_prose};

/// Distinguishes a stated requirement change from an unrelated invariant that must not regress.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExpectationRole {
    #[default]
    RegressionInvariant,
    TaskRequirement,
}

/// Verdict emitted for a requirement-derived runtime scenario or individual field assertion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RequirementRuntimeVerdict {
    /// Stated task requirement passed on stable `HEAD` with no unrelated regressions.
    IntendedChangeMatched,
    /// Unrelated invariant passed on stable `DIFF_BASE` and reproducibly broke on `HEAD`.
    ConfirmedRegression,
    /// Explicit task requirement failed reproducibly on stable `HEAD`.
    RequirementMismatch,
    /// Regression invariant already failed identically on stable `DIFF_BASE`.
    PreExistingFailure,
    /// New operation without a `DIFF_BASE` baseline satisfied all requirements on stable `HEAD`.
    RequirementSatisfiedNoBaseline,
    /// New operation without a `DIFF_BASE` baseline reproducibly violated a requirement on `HEAD`.
    RequirementViolatedNoBaseline,
    /// `DIFF_BASE` rounds conflicted on decisive fields.
    FlakyBase,
    /// `HEAD` rounds conflicted on decisive fields.
    FlakyHead,
    /// Runtime verification could not reach a stable classification.
    Inconclusive,
    /// Runtime verification was intentionally skipped (fork, disabled execution, revoked profile).
    Skipped,
}

impl RequirementRuntimeVerdict {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IntendedChangeMatched => "INTENDED_CHANGE_MATCHED",
            Self::ConfirmedRegression => "CONFIRMED_REGRESSION",
            Self::RequirementMismatch => "REQUIREMENT_MISMATCH",
            Self::PreExistingFailure => "PRE_EXISTING_FAILURE",
            Self::RequirementSatisfiedNoBaseline => "REQUIREMENT_SATISFIED_NO_BASELINE",
            Self::RequirementViolatedNoBaseline => "REQUIREMENT_VIOLATED_NO_BASELINE",
            Self::FlakyBase => "FLAKY_BASE",
            Self::FlakyHead => "FLAKY_HEAD",
            Self::Inconclusive => "INCONCLUSIVE",
            Self::Skipped => "SKIPPED",
        }
    }
}

/// Per-expectation field-scoped evaluation record proving field A never excuses field B.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FieldExpectationOutcome {
    pub expectation_id: String,
    pub observation_id: String,
    pub field_label: String,
    pub role: ExpectationRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_passed: Option<bool>,
    pub head_passed: bool,
    pub verdict: RequirementRuntimeVerdict,
    pub detail: String,
}

/// Advisory runtime verification result attached to one [`super::RequirementAssessmentRow`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RequirementRuntimeOutcome {
    pub verdict: RequirementRuntimeVerdict,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_digest: Option<Sha256Digest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supporting_excerpt: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub field_outcomes: Vec<FieldExpectationOutcome>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_ids: Vec<EvidenceId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap_code: Option<String>,
}

impl RequirementRuntimeOutcome {
    /// Returns a control-neutral, redacted copy safe for durable storage and reports.
    #[must_use]
    pub fn clean(&self, redactor: &Redactor) -> Self {
        let clean_text = |s: &str| neutralize_prose(&redactor.redact(s));
        Self {
            verdict: self.verdict,
            detail: clean_text(&self.detail),
            cache_digest: self.cache_digest.clone(),
            supporting_excerpt: self.supporting_excerpt.as_deref().map(clean_text),
            field_outcomes: self
                .field_outcomes
                .iter()
                .map(|f| FieldExpectationOutcome {
                    expectation_id: clean_text(&f.expectation_id),
                    observation_id: clean_text(&f.observation_id),
                    field_label: clean_text(&f.field_label),
                    role: f.role,
                    base_passed: f.base_passed,
                    head_passed: f.head_passed,
                    verdict: f.verdict,
                    detail: clean_text(&f.detail),
                })
                .collect(),
            evidence_ids: self.evidence_ids.clone(),
            gap_code: self.gap_code.as_deref().map(clean_text),
        }
    }
}
