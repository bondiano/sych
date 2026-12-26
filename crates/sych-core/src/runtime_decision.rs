//! Pure multi-round runtime stability classifier and offline replay contract.
//!
//! Operates strictly on ordered round records, explicit expectations, and a versioned
//! [`ComparisonPolicy`]. Makes zero I/O, process, scheduling, or model calls.

mod decide;
mod eval;
#[cfg(test)]
mod tests;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::runtime_obs::{
    ObservationComparison, ObservationIdentity, ObservedEvent, RuntimeObservationReport,
    ScalarValue,
};
use crate::{EvidenceId, Redactor, SchemaVersion, SourceSide, neutralize_prose};

pub use decide::{decide_runtime_rounds, replay_runtime_decision};

/// Default number of initial agreeing `DIFF_BASE` rounds required before accepting the baseline.
pub const DEFAULT_INITIAL_BASE_ROUNDS: u32 = 2;
/// Default number of initial `HEAD` rounds when head matches a stable baseline.
pub const DEFAULT_INITIAL_HEAD_ROUNDS: u32 = 1;
/// Default number of agreeing `HEAD` rounds required to confirm a difference or regression.
pub const DEFAULT_CONFIRM_HEAD_ROUNDS: u32 = 2;
/// Default finite cap on rounds executed per side.
pub const DEFAULT_MAX_ROUNDS_PER_SIDE: u32 = 4;
/// Hard upper bound accepted by config validation for `max_rounds_per_side`.
pub const MAX_ALLOWED_ROUNDS_PER_SIDE: u32 = 10;
/// Default finite wall-clock budget across all rounds of one scenario (120 seconds).
pub const DEFAULT_MAX_TOTAL_ELAPSED_MS: u64 = 120_000;

const fn default_initial_base_rounds() -> u32 {
    DEFAULT_INITIAL_BASE_ROUNDS
}

const fn default_initial_head_rounds() -> u32 {
    DEFAULT_INITIAL_HEAD_ROUNDS
}

const fn default_confirm_head_rounds() -> u32 {
    DEFAULT_CONFIRM_HEAD_ROUNDS
}

const fn default_max_rounds_per_side() -> u32 {
    DEFAULT_MAX_ROUNDS_PER_SIDE
}

const fn default_max_total_elapsed_ms() -> u64 {
    DEFAULT_MAX_TOTAL_ELAPSED_MS
}

/// Versioned policy bounding repeated `DIFF_BASE` / `HEAD` runtime rounds and volatile masking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComparisonPolicy {
    pub schema_version: SchemaVersion,
    #[serde(default = "default_initial_base_rounds")]
    pub initial_base_rounds: u32,
    #[serde(default = "default_initial_head_rounds")]
    pub initial_head_rounds: u32,
    #[serde(default = "default_confirm_head_rounds")]
    pub confirm_head_rounds: u32,
    #[serde(default = "default_max_rounds_per_side")]
    pub max_rounds_per_side: u32,
    #[serde(default = "default_max_total_elapsed_ms")]
    pub max_total_elapsed_ms: u64,
    /// Scalar field names (or `observation_id.field`) eligible for audited volatile masking.
    /// Fields referenced by an explicit [`RuntimeExpectation`] are never masked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub eligible_volatile_fields: Vec<String>,
}

impl Default for ComparisonPolicy {
    fn default() -> Self {
        Self {
            schema_version: SchemaVersion,
            initial_base_rounds: DEFAULT_INITIAL_BASE_ROUNDS,
            initial_head_rounds: DEFAULT_INITIAL_HEAD_ROUNDS,
            confirm_head_rounds: DEFAULT_CONFIRM_HEAD_ROUNDS,
            max_rounds_per_side: DEFAULT_MAX_ROUNDS_PER_SIDE,
            max_total_elapsed_ms: DEFAULT_MAX_TOTAL_ELAPSED_MS,
            eligible_volatile_fields: Vec::new(),
        }
    }
}

impl ComparisonPolicy {
    /// Returns validation problems as `(sub_field, message)`.
    #[must_use]
    pub fn problems(&self) -> Vec<(&'static str, &'static str)> {
        let mut out = Vec::new();
        if self.initial_base_rounds == 0 {
            out.push(("initial_base_rounds", "must be at least 1"));
        }

        if self.initial_head_rounds == 0 {
            out.push(("initial_head_rounds", "must be at least 1"));
        }

        if self.confirm_head_rounds == 0 {
            out.push(("confirm_head_rounds", "must be at least 1"));
        }

        if self.max_rounds_per_side == 0 || self.max_rounds_per_side > MAX_ALLOWED_ROUNDS_PER_SIDE {
            out.push(("max_rounds_per_side", "must be between 1 and 10"));
        }

        if self.initial_base_rounds > self.max_rounds_per_side {
            out.push(("initial_base_rounds", "cannot exceed max_rounds_per_side"));
        }

        if self.initial_head_rounds > self.max_rounds_per_side {
            out.push(("initial_head_rounds", "cannot exceed max_rounds_per_side"));
        }

        if self.confirm_head_rounds > self.max_rounds_per_side {
            out.push(("confirm_head_rounds", "cannot exceed max_rounds_per_side"));
        }

        if self.max_total_elapsed_ms == 0 {
            out.push(("max_total_elapsed_ms", "must be greater than zero"));
        }

        if self
            .eligible_volatile_fields
            .iter()
            .any(|f| f.trim().is_empty())
        {
            out.push((
                "eligible_volatile_fields",
                "entries must not be empty or whitespace",
            ));
        }

        out
    }
}

/// Explicit assertion that distinguishes a confirmed regression from a plain behavioral change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RuntimeExpectation {
    ScalarEquals {
        observation_id: String,
        field: String,
        expected: ScalarValue,
    },
    EventsEqual {
        observation_id: String,
        expected: Vec<ObservedEvent>,
    },
    EventCountEquals {
        observation_id: String,
        event_name: String,
        expected_count: u32,
    },
    ExitCodeEquals {
        observation_id: String,
        expected: i32,
    },
}

/// Outcome of one isolated execution round on either `DIFF_BASE` or `HEAD`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RoundOutcome {
    Observed {
        report: Box<RuntimeObservationReport>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        evidence_id: Option<EvidenceId>,
    },
    ResetFailed {
        detail: String,
    },
    InfrastructureFailure {
        detail: String,
    },
    ParseFailed {
        detail: String,
    },
}

/// One executed round in the ordered sequence supplied to [`decide_runtime_rounds`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoundRecord {
    pub side: SourceSide,
    pub round: u32,
    pub elapsed_ms: u64,
    pub outcome: RoundOutcome,
}

/// External lifecycle/budget status of the enclosing run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RunBudgetState {
    #[default]
    Active,
    Cancelled,
    Superseded,
    BudgetExhausted,
}

/// Concrete reason a multi-round check terminated without a definitive stable verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InconclusiveReason {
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

/// Final classification emitted by [`decide_runtime_rounds`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RuntimeVerdict {
    /// Stable base and head agreed on all compared fields and satisfied all expectations.
    StableEqual,
    /// Stable base and head differed reproducibly without violating any explicit expectation.
    StableChangeNoRegression,
    /// Stable passing base plus reproducibly violated explicit expectation on head.
    ConfirmedRegression,
    /// Explicit expectation already fails on the stable baseline.
    PreExistingFailure,
    /// Baseline rounds disagreed on decisive values within the retry bound.
    FlakyBase,
    /// Head rounds conflicted on decisive values within the retry bound.
    FlakyHead,
    /// Check could not reach a stable classification for a specific reason.
    Inconclusive { reason: InconclusiveReason },
}

/// Audit entry recording every volatile-field masking decision (applied or refused).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MaskedFieldAudit {
    pub observation_id: String,
    pub field: String,
    pub masked: bool,
    pub reason: String,
}

/// Record of one explicit [`RuntimeExpectation`] that failed against an observed report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExpectationViolation {
    pub observation_id: String,
    pub description: String,
    pub actual: String,
}

/// Final deterministic decision over repeated `DIFF_BASE` and `HEAD` runtime rounds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuntimeDecision {
    pub schema_version: SchemaVersion,
    pub verdict: RuntimeVerdict,
    pub stopping_reason: String,
    pub base_attempts: u32,
    pub head_attempts: u32,
    pub total_elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub compared_fields: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violated_expectations: Vec<ExpectationViolation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<ObservationComparison>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub masked_fields: Vec<MaskedFieldAudit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_ids: Vec<EvidenceId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_identity: Option<ObservationIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_identity: Option<ObservationIdentity>,
}

impl RuntimeDecision {
    /// Returns a redacted, control-neutral copy safe for reports and logs.
    #[must_use]
    pub fn clean(&self, redactor: &Redactor) -> Self {
        let clean_text = |s: &str| neutralize_prose(&redactor.redact(s));
        Self {
            schema_version: self.schema_version,
            verdict: self.verdict,
            stopping_reason: clean_text(&self.stopping_reason),
            base_attempts: self.base_attempts,
            head_attempts: self.head_attempts,
            total_elapsed_ms: self.total_elapsed_ms,
            compared_fields: self.compared_fields.iter().map(|f| clean_text(f)).collect(),
            violated_expectations: self
                .violated_expectations
                .iter()
                .map(|v| ExpectationViolation {
                    observation_id: clean_text(&v.observation_id),
                    description: clean_text(&v.description),
                    actual: clean_text(&v.actual),
                })
                .collect(),
            comparison: self.comparison.as_ref().map(|c| c.clean(redactor)),
            masked_fields: self
                .masked_fields
                .iter()
                .map(|m| MaskedFieldAudit {
                    observation_id: clean_text(&m.observation_id),
                    field: clean_text(&m.field),
                    masked: m.masked,
                    reason: clean_text(&m.reason),
                })
                .collect(),
            evidence_ids: self.evidence_ids.clone(),
            base_identity: self.base_identity.as_ref().map(|id| id.clean(redactor)),
            head_identity: self.head_identity.as_ref().map(|id| id.clean(redactor)),
        }
    }
}

/// Step returned by the pure state machine [`decide_runtime_rounds`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionStep {
    RequestRound { side: SourceSide, reason: String },
    Final(Box<RuntimeDecision>),
}

/// Self-contained round trace that [`replay_runtime_decision`] evaluates offline deterministically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SavedRoundSequence {
    pub schema_version: SchemaVersion,
    pub policy: ComparisonPolicy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expectations: Vec<RuntimeExpectation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rounds: Vec<RoundRecord>,
    #[serde(default)]
    pub run_state: RunBudgetState,
}
