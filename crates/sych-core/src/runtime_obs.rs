//! Versioned structured runtime observations and pure `DIFF_BASE` vs `HEAD` comparison.
//!
//! Each observation report is bound to one explicit commit (`DIFF_BASE` or `HEAD`), scenario ID,
//! input digest, approved profile, pinned runner image digest, environment digest, and optional
//! seed. Comparing two reports exposes scalar diffs, ordered event sequence diffs, and explicit
//! gaps when inputs are missing or incompatible; a difference alone never establishes a defect
//! or alters merge policy.

mod compare;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    EvidenceId, GitObjectId, Redactor, SchemaVersion, Sha256Digest, SourceSide, neutralize_prose,
};

pub use compare::{CompareInput, compare_observations};

/// Provenance binding one runtime observation report to a single side and execution context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ObservationIdentity {
    /// Actual Git commit observed (`DIFF_BASE` commit or `HEAD` commit).
    pub commit_oid: GitObjectId,
    /// Reviewed side (`DiffBase` or `Head`); base and head identities stay strictly distinct.
    pub side: SourceSide,
    /// Stable scenario identifier within the check profile.
    pub scenario_id: String,
    /// Canonical SHA-256 digest of the profile invocation and scenario input.
    pub input_digest: Sha256Digest,
    /// Approved execution profile name.
    pub profile_name: String,
    /// Pinned container image reference (`name@sha256:...`).
    pub runner_image_digest: String,
    /// Canonical SHA-256 digest of the execution environment and isolation bounds.
    pub environment_digest: Sha256Digest,
    /// Deterministic seed supplied to or recorded by the fixture runner, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
}

/// Typed scalar value captured by a structured runtime fixture.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum ScalarValue {
    Null,
    Bool(bool),
    Integer(i64),
    /// Validated finite decimal representation (string-encoded for exact cross-language equality).
    Decimal(String),
    /// Bounded, redacted UTF-8 text.
    Text(String),
}

impl fmt::Display for ScalarValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => f.write_str("null"),
            Self::Bool(b) => write!(f, "{b}"),
            Self::Integer(n) => write!(f, "{n}"),
            Self::Decimal(d) => f.write_str(d),
            Self::Text(t) => write!(f, "{t:?}"),
        }
    }
}

/// One ordered event emitted by a runtime fixture.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct ObservedEvent {
    pub name: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, ScalarValue>,
}

/// Named scalar values and ordered event sequence collected for one observation ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScenarioObservation {
    pub id: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub scalars: BTreeMap<String, ScalarValue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<ObservedEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub truncation_notes: Vec<String>,
}

/// Kind of bounded runtime artifact captured during an isolated browser or scenario run (`#371`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeArtifactKind {
    Screenshot,
    Trace,
    ConsoleLog,
}

/// Whether a runtime artifact was stored under access control or explicitly omitted for safety.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RuntimeArtifactStatus {
    Stored,
    Omitted,
}

/// Bounded metadata for a screenshot, trace, or log captured during a runtime observation round.
///
/// Raw artifact bytes are stored separately under tenant/access-scope partitioning and retention;
/// an artifact that cannot be safely redacted is recorded as [`RuntimeArtifactStatus::Omitted`].
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct ObservedArtifact {
    pub observation_id: String,
    pub name: String,
    pub kind: RuntimeArtifactKind,
    pub content_type: String,
    pub status: RuntimeArtifactStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<Sha256Digest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_role: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub redacted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omitted_reason: Option<String>,
}

/// Versioned runtime observation report produced by one isolated run on one side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuntimeObservationReport {
    pub schema_version: SchemaVersion,
    pub identity: ObservationIdentity,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observations: Vec<ScenarioObservation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<ObservedArtifact>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub truncation_notes: Vec<String>,
}

/// Explicit limits enforced while computing a bounded comparison diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffBounds {
    pub max_observations: usize,
    pub max_scalar_diffs: usize,
    pub max_events_preview: usize,
    pub max_value_bytes: usize,
}

impl Default for DiffBounds {
    fn default() -> Self {
        Self {
            max_observations: 64,
            max_scalar_diffs: 64,
            max_events_preview: 32,
            max_value_bytes: 256,
        }
    }
}

/// Difference on one named scalar field between `DIFF_BASE` and `HEAD`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScalarDiff {
    Added {
        field: String,
        head: ScalarValue,
    },
    Removed {
        field: String,
        base: ScalarValue,
    },
    Changed {
        field: String,
        base: ScalarValue,
        head: ScalarValue,
    },
}

/// Whether two differing event sequences hold the same multiset in a new order or changed content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EventDiffKind {
    /// Identical event multiset emitted in a different order.
    OrderChanged,
    /// Events were added, removed, or changed in name or attributes.
    ContentChanged,
}

/// Bounded diff between two ordered event sequences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventSequenceDiff {
    pub kind: EventDiffKind,
    pub first_divergent_index: usize,
    pub base_len: usize,
    pub head_len: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub base_events: Vec<ObservedEvent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub head_events: Vec<ObservedEvent>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// Bounded differences found on one matched observation ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ObservationDiff {
    pub observation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code_base: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code_head: Option<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scalar_diffs: Vec<ScalarDiff>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_diff: Option<EventSequenceDiff>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub truncation_notes: Vec<String>,
}

/// Specific reason a `DIFF_BASE` vs `HEAD` comparison is incomplete or incompatible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ComparisonGapCode {
    MissingBase,
    MissingHead,
    BaseExecutionFailed,
    BaseParseFailed,
    HeadExecutionFailed,
    HeadParseFailed,
    InvalidSideBinding,
    ScenarioMismatch,
    ProfileMismatch,
    RunnerImageMismatch,
    InputDigestMismatch,
    EnvironmentDigestMismatch,
    SeedMismatch,
    DuplicateObservationId,
    MissingBaseObservation,
    MissingHeadObservation,
}

/// Concrete gap explaining why a pair of observations could not be compared completely.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComparisonGap {
    pub code: ComparisonGapCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation_id: Option<String>,
    pub detail: String,
}

/// Outcome of comparing one `DIFF_BASE` and `HEAD` structured observation pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ObservationComparisonStatus {
    /// Both sides matched identities, contained no gaps, and produced identical values and order.
    Identical,
    /// Both sides were comparable and differed in exit code, scalars, or event sequence/order.
    Changed,
    /// One side was missing/unparseable, identities mismatched, or observations had gaps.
    Incomplete,
}

/// Stored and rendered comparison of one `DIFF_BASE` vs `HEAD` observation pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ObservationComparison {
    pub schema_version: SchemaVersion,
    pub status: ObservationComparisonStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_identity: Option<ObservationIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_identity: Option<ObservationIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_evidence_id: Option<EvidenceId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_evidence_id: Option<EvidenceId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diffs: Vec<ObservationDiff>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<ComparisonGap>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub truncation_notes: Vec<String>,
}

pub(crate) fn clean_text(redactor: &Redactor, text: &str) -> String {
    neutralize_prose(&redactor.redact(text))
}

pub(crate) fn clean_artifact(redactor: &Redactor, artifact: &ObservedArtifact) -> ObservedArtifact {
    ObservedArtifact {
        observation_id: clean_text(redactor, &artifact.observation_id),
        name: clean_text(redactor, &artifact.name),
        kind: artifact.kind,
        content_type: clean_text(redactor, &artifact.content_type),
        status: artifact.status,
        sha256: artifact.sha256.clone(),
        size_bytes: artifact.size_bytes,
        storage_role: artifact
            .storage_role
            .as_deref()
            .map(|r| clean_text(redactor, r)),
        redacted: artifact.redacted,
        omitted_reason: artifact
            .omitted_reason
            .as_deref()
            .map(|r| clean_text(redactor, r)),
    }
}

pub(crate) fn clean_scalar(redactor: &Redactor, key: &str, value: &ScalarValue) -> ScalarValue {
    match value {
        ScalarValue::Text(t) => ScalarValue::Text(neutralize_prose(&redactor.redact_field(key, t))),
        other => other.clone(),
    }
}

pub(crate) fn clean_event(redactor: &Redactor, event: &ObservedEvent) -> ObservedEvent {
    ObservedEvent {
        name: clean_text(redactor, &event.name),
        attributes: event
            .attributes
            .iter()
            .map(|(k, v)| (clean_text(redactor, k), clean_scalar(redactor, k, v)))
            .collect(),
    }
}

impl ObservationIdentity {
    /// Returns a redacted, control-neutral copy safe for reports and logs.
    #[must_use]
    pub fn clean(&self, redactor: &Redactor) -> Self {
        Self {
            commit_oid: self.commit_oid.clone(),
            side: self.side,
            scenario_id: clean_text(redactor, &self.scenario_id),
            input_digest: self.input_digest.clone(),
            profile_name: clean_text(redactor, &self.profile_name),
            runner_image_digest: clean_text(redactor, &self.runner_image_digest),
            environment_digest: self.environment_digest.clone(),
            seed: self
                .seed
                .as_deref()
                .map(|s| neutralize_prose(&redactor.redact_field("seed", s))),
        }
    }
}

impl ScenarioObservation {
    /// Returns a redacted, control-neutral copy safe for reports and logs.
    #[must_use]
    pub fn clean(&self, redactor: &Redactor) -> Self {
        Self {
            id: clean_text(redactor, &self.id),
            scalars: self
                .scalars
                .iter()
                .map(|(k, v)| (clean_text(redactor, k), clean_scalar(redactor, k, v)))
                .collect(),
            events: self
                .events
                .iter()
                .map(|e| clean_event(redactor, e))
                .collect(),
            exit_code: self.exit_code,
            truncated: self.truncated,
            truncation_notes: self
                .truncation_notes
                .iter()
                .map(|n| clean_text(redactor, n))
                .collect(),
        }
    }
}

impl RuntimeObservationReport {
    /// Returns a redacted, control-neutral copy safe for reports and logs.
    #[must_use]
    pub fn clean(&self, redactor: &Redactor) -> Self {
        Self {
            schema_version: self.schema_version,
            identity: self.identity.clean(redactor),
            observations: self
                .observations
                .iter()
                .map(|o| o.clean(redactor))
                .collect(),
            artifacts: self
                .artifacts
                .iter()
                .map(|a| clean_artifact(redactor, a))
                .collect(),
            truncated: self.truncated,
            truncation_notes: self
                .truncation_notes
                .iter()
                .map(|n| clean_text(redactor, n))
                .collect(),
        }
    }
}

impl ObservationComparison {
    /// Returns a redacted, control-neutral copy safe for reports and logs.
    #[must_use]
    pub fn clean(&self, redactor: &Redactor) -> Self {
        Self {
            schema_version: self.schema_version,
            status: self.status,
            base_identity: self.base_identity.as_ref().map(|i| i.clean(redactor)),
            head_identity: self.head_identity.as_ref().map(|i| i.clean(redactor)),
            base_evidence_id: self.base_evidence_id,
            head_evidence_id: self.head_evidence_id,
            diffs: self.diffs.iter().map(|d| clean_diff(redactor, d)).collect(),
            gaps: self
                .gaps
                .iter()
                .map(|g| ComparisonGap {
                    code: g.code,
                    observation_id: g
                        .observation_id
                        .as_deref()
                        .map(|id| clean_text(redactor, id)),
                    detail: clean_text(redactor, &g.detail),
                })
                .collect(),
            truncated: self.truncated,
            truncation_notes: self
                .truncation_notes
                .iter()
                .map(|n| clean_text(redactor, n))
                .collect(),
        }
    }
}

fn clean_diff(redactor: &Redactor, diff: &ObservationDiff) -> ObservationDiff {
    let scalar_diffs = diff
        .scalar_diffs
        .iter()
        .map(|sd| match sd {
            ScalarDiff::Added { field, head } => ScalarDiff::Added {
                field: clean_text(redactor, field),
                head: clean_scalar(redactor, field, head),
            },
            ScalarDiff::Removed { field, base } => ScalarDiff::Removed {
                field: clean_text(redactor, field),
                base: clean_scalar(redactor, field, base),
            },
            ScalarDiff::Changed { field, base, head } => ScalarDiff::Changed {
                field: clean_text(redactor, field),
                base: clean_scalar(redactor, field, base),
                head: clean_scalar(redactor, field, head),
            },
        })
        .collect();
    let event_diff = diff.event_diff.as_ref().map(|ed| EventSequenceDiff {
        kind: ed.kind,
        first_divergent_index: ed.first_divergent_index,
        base_len: ed.base_len,
        head_len: ed.head_len,
        base_events: ed
            .base_events
            .iter()
            .map(|e| clean_event(redactor, e))
            .collect(),
        head_events: ed
            .head_events
            .iter()
            .map(|e| clean_event(redactor, e))
            .collect(),
        truncated: ed.truncated,
    });
    ObservationDiff {
        observation_id: clean_text(redactor, &diff.observation_id),
        exit_code_base: diff.exit_code_base,
        exit_code_head: diff.exit_code_head,
        scalar_diffs,
        event_diff,
        truncated: diff.truncated,
        truncation_notes: diff
            .truncation_notes
            .iter()
            .map(|n| clean_text(redactor, n))
            .collect(),
    }
}
