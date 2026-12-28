//! Versioned domain contracts for stage-isolated quality evaluation (`#361`):
//! boundary inputs for discovery, verification and deduplication, per-stage attribution,
//! threshold policies and comparison verdicts.

mod revision;

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use revision::{
    PriorSuggestionFixture, RevisionContinuityStageCase, RevisionContinuityVariant,
};

use crate::requirements::RequirementRuntimeVerdict;
use crate::runtime_obs::RuntimeObservationReport;
use crate::typed_checks::TypedChecksProfile;
use crate::{FindingCategory, RepoPath, SchemaVersion, Severity, SourceSide};

/// Which review pipeline stage an evaluation report measures.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum EvalStage {
    #[default]
    All,
    Discovery,
    Verification,
    Deduplication,
    Expectations,
    RevisionContinuity,
}

impl EvalStage {
    /// Canonical lowercase identifier used in reports, thresholds and CLI output.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Discovery => "discovery",
            Self::Verification => "verification",
            Self::Deduplication => "deduplication",
            Self::Expectations => "expectations",
            Self::RevisionContinuity => "revision_continuity",
        }
    }
}

impl fmt::Display for EvalStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The furthest pipeline stage reached by a missed labelled defect.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum LossStage {
    NotShown,
    DiscoveryFailed,
    NotDiscovered,
    VoteFiltered,
    VerifierRejected,
    VerifierUnresolved,
    DedupLost,
    ConfirmedUnmatched,
}

impl LossStage {
    /// Canonical lowercase name for stage-loss reporting.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotShown => "not_shown",
            Self::DiscoveryFailed => "discovery_failed",
            Self::NotDiscovered => "not_discovered",
            Self::VoteFiltered => "vote_filtered",
            Self::VerifierRejected => "verifier_rejected",
            Self::VerifierUnresolved => "verifier_unresolved",
            Self::DedupLost => "dedup_lost",
            Self::ConfirmedUnmatched => "confirmed_unmatched",
        }
    }
}

impl fmt::Display for LossStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

const fn default_head_side() -> SourceSide {
    SourceSide::Head
}

/// Snapshot-independent anchor coordinates resolved against a case's pinned `LocalSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SymbolicLocation {
    #[serde(default = "default_head_side")]
    pub side: SourceSide,
    pub path: RepoPath,
    pub start_line: u32,
    pub end_line: u32,
}

/// Fixed candidate input submitted directly to the production verifier with zero discovery calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SymbolicCandidate {
    /// Stable candidate identifier within the stage case (e.g. `cand-1`).
    pub id: String,
    /// Optional stable defect identifier for loss attribution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defect_id: Option<String>,
    pub category: FindingCategory,
    pub claim: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub causal_chain: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub consequence: String,
    pub anchors: Vec<SymbolicLocation>,
    pub proposed_severity: Severity,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub disproof_question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_slot: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_model: Option<String>,
}

/// One quality case and the fixed candidates replayed against its pinned evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VerificationStageCase {
    pub case_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair: Option<String>,
    pub candidates: Vec<SymbolicCandidate>,
}

/// A labelled defect expected to survive deduplication and remain traceable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExpectedDefectRef {
    pub defect_id: String,
    pub category: FindingCategory,
    pub locations: Vec<SymbolicLocation>,
    /// Optional substring that must appear in the surviving finding's title or explanation
    /// (primary or `also`), proving distinct defects on overlapping lines stayed distinguishable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_phrase: Option<String>,
}

/// One confirmed candidate entering the production deduplication/merging code paths
/// (`validate_verdicts` duplicate absorption + `merge_overlapping`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeduplicationCandidateInput {
    pub candidate_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defect_id: Option<String>,
    /// Earlier candidate id (`cand-M`) describing the exact same defect (for `same_defect_as`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_defect_as: Option<String>,
    pub category: FindingCategory,
    pub severity: Severity,
    pub title: String,
    pub explanation: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub triggering_conditions: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub consequence: String,
    pub anchors: Vec<SymbolicLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_slot: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
}

/// One deterministic deduplication case exercising duplicate merging and overlapping defects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeduplicationStageCase {
    pub case_id: String,
    pub language: String,
    /// Inline head files materialized into a pinned snapshot so production `validate_verdicts`
    /// and `merge_overlapping` resolve real `CodeRef`s.
    pub files: BTreeMap<String, String>,
    pub expected_defects: Vec<ExpectedDefectRef>,
    /// Expected number of top-level findings after duplicate absorption and overlap merging.
    pub expected_top_level_findings: u32,
    /// Expected count of candidates collapsed via `same_defect_as` duplicate absorption.
    #[serde(default)]
    pub expected_collapsed_duplicates: u32,
    /// Expected number of distinct defects preserved in `Finding.also`.
    #[serde(default)]
    pub expected_also_entries: u32,
    pub candidates: Vec<DeduplicationCandidateInput>,
}

/// One `HEAD` implementation variant inside a paired `#370` expectation stage fixture, carrying
/// unique leak canaries that must NEVER appear inside outgoing `expectation_oracle` prompts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExpectationHeadVariant {
    pub variant_id: String,
    /// Unique diff canary string that must never leak into oracle prompts.
    pub diff_canary: String,
    /// Unique HEAD source canary string that must never leak into oracle prompts.
    pub head_source_canary: String,
    /// Unique HEAD observation canary string that must never leak into oracle prompts.
    pub head_obs_canary: String,
    /// Simulated `HEAD` observation reports emitted by executing the frozen derived plan.
    pub head_observations: Vec<RuntimeObservationReport>,
    /// Expected verdict per derived criterion ID (`REQ-1` -> `INTENDED_CHANGE_MATCHED` etc.).
    pub expected_verdicts: BTreeMap<String, RequirementRuntimeVerdict>,
}

/// One paired `#370` head-blind expectation stage case exercising zero-leak derivation, freeze
/// caching across differing `HEAD`s, and deterministic classification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExpectationStageCase {
    pub case_id: String,
    pub language: String,
    pub requirements_markdown: String,
    pub profile_name: String,
    pub operation_contract: TypedChecksProfile,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub base_observations: Vec<RuntimeObservationReport>,
    pub expected_derived_count: usize,
    #[serde(default)]
    pub expected_rejected_count: usize,
    pub head_variants: Vec<ExpectationHeadVariant>,
}

/// Stage-specific payload inside [`EvalStageInput`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "stage", rename_all = "snake_case", deny_unknown_fields)]
pub enum EvalStageInputPayload {
    Verification {
        cases: Vec<VerificationStageCase>,
    },
    Deduplication {
        cases: Vec<DeduplicationStageCase>,
    },
    Expectations {
        cases: Vec<ExpectationStageCase>,
    },
    RevisionContinuity {
        cases: Vec<RevisionContinuityStageCase>,
    },
}

/// Versioned boundary input document for isolated stage evaluation (`sych eval measure --stage`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EvalStageInput {
    pub schema_version: SchemaVersion,
    pub suite: String,
    pub payload: EvalStageInputPayload,
}

/// Attribution of a single labelled defect to its case, stable defect ID, and stage.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DefectAttribution {
    pub case_id: String,
    pub defect_id: String,
    pub stage: LossStage,
    pub detail: String,
}

/// Metadata identifying one measured evaluation report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReportMetadata {
    pub report: String,
    pub suite: String,
    pub stage: EvalStage,
    pub variant: String,
    pub models: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suite_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub runs_per_case: u32,
}

/// Summary metrics for a single measured stage.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StageSummary {
    pub stage: EvalStage,
    pub runs: u32,
    pub errors: u32,
    #[serde(default)]
    pub provider_errors: u32,
    #[serde(default)]
    pub missing_measurements: u32,
    pub expected_findings: u32,
    pub matched_expected: u32,
    pub recall: Option<f64>,
    pub precision: Option<f64>,
    pub clean_runs: u32,
    pub clean_false_positive_rate: Option<f64>,
    pub clean_false_finding_rate: Option<f64>,
    #[serde(default)]
    pub discovery_attempts: u32,
    #[serde(default)]
    pub verifier_attempts: u32,
    #[serde(default)]
    pub duplicate_collapsed: u32,
    #[serde(default)]
    pub distinct_defects_preserved: u32,
    pub cost_known_micro_usd: u64,
    pub unknown_cost_attempts: u32,
    pub latency_ms_p50: Option<u64>,
    pub latency_ms_p95: Option<u64>,
}

/// Per-stage delta between baseline (`reports[0]`) and candidate (`reports[1]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StageDelta {
    pub stage: EvalStage,
    pub recall_delta: Option<f64>,
    pub precision_delta: Option<f64>,
    pub clean_false_positive_rate_delta: Option<f64>,
    pub clean_false_finding_rate_delta: Option<f64>,
    pub cost_known_micro_usd_delta: i64,
    pub latency_ms_p95_delta: Option<i64>,
    pub baseline_recall: Option<f64>,
    pub candidate_recall: Option<f64>,
    pub baseline_clean_false_positive_rate: Option<f64>,
    pub candidate_clean_false_positive_rate: Option<f64>,
    pub baseline_cost_known_micro_usd: u64,
    pub candidate_cost_known_micro_usd: u64,
    pub baseline_latency_ms_p95: Option<u64>,
    pub candidate_latency_ms_p95: Option<u64>,
}

const fn default_repeat_confirmations() -> u32 {
    2
}

/// Calibrated acceptance bounds for one pipeline stage.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StageThreshold {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_recall: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_recall_drop: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_clean_false_positive_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_clean_fp_increase: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_micro_usd: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_latency_p95_ms: Option<u64>,
    #[serde(default = "default_repeat_confirmations")]
    pub min_repeat_confirmations: u32,
}

/// Versioned per-stage quality thresholds used by `sych eval compare --thresholds`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EvalThresholds {
    pub schema_version: SchemaVersion,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suite: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibrated_from_revision: Option<String>,
    pub stages: BTreeMap<EvalStage, StageThreshold>,
}

/// One breached threshold recorded in a regression or fluctuation verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StageRegression {
    pub stage: EvalStage,
    pub metric: String,
    pub baseline: String,
    pub candidate: String,
    pub threshold: String,
    pub detail: String,
}

/// Distinct gate classification emitted by `sych eval compare`.
/// Missing measurements, provider outages and incompatible baselines never count as a pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "status",
    rename_all = "SCREAMING_SNAKE_CASE",
    deny_unknown_fields
)]
pub enum ComparisonVerdict {
    Pass,
    RegressionConfirmed {
        regressions: Vec<StageRegression>,
    },
    IsolatedFluctuation {
        warnings: Vec<StageRegression>,
    },
    ProviderOutage {
        provider_errors: u32,
        detail: String,
    },
    IncompatibleBaseline {
        reasons: Vec<String>,
    },
    IncompleteMeasurement {
        missing_cases: Vec<String>,
        skipped: Vec<String>,
        detail: String,
    },
}

/// One measured run's summary outcome for side-by-side case comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CaseOutcome {
    pub matched_expected: u32,
    pub correctness_findings: u32,
    pub labelled_findings: u32,
    pub unknown_kept: Option<bool>,
}

/// One report side in [`EvalComparisonDocument`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComparedSide {
    pub report: String,
    pub stage: EvalStage,
    pub variant: String,
    pub models: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suite_sha256: Option<String>,
    pub runs_per_case: u32,
    pub summary: StageSummary,
    pub totals: serde_json::Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub voting_thresholds: Vec<serde_json::Value>,
}

/// Versioned comparison document emitted by `sych eval compare`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EvalComparisonDocument {
    pub schema_version: SchemaVersion,
    pub suite: String,
    pub stage: EvalStage,
    /// Shared config hash across reports; `null` when reports differ in models or predate it.
    pub config_sha256: Option<String>,
    /// Shared canonical `budgets` hash across matched-budget reports, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_sha256: Option<String>,
    pub cases: usize,
    pub metadata: Vec<ReportMetadata>,
    pub reports: Vec<ComparedSide>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stage_deltas: Vec<StageDelta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lost_defects: Vec<DefectAttribution>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gained_defects: Vec<DefectAttribution>,
    /// Per case, per report (in `reports` order), the outcome of each run.
    pub differing: BTreeMap<String, Vec<Vec<Option<CaseOutcome>>>>,
    pub verdict: ComparisonVerdict,
}
