//! Scope and the immutable review result.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::config::{BillingKind, Enforcement};
use crate::kept_checks::KeptCheckReplayResult;
use crate::requirements::RequirementsReport;
use crate::revision_link::RevisionContinuityCounts;
use crate::{
    Candidate, Coverage, EvidenceManifestId, ExecutionOutcome, Finding, FindingId, MicroUsd,
    Obligation, ObligationId, PolicySnapshotId, ProjectHistory, ProjectReviewMeta, Recommendation,
    RepoPath, ResultId, ReviewRouting, ReviewTarget, ReviewUnitId, RiskLevel, RunId, SchemaVersion,
    SourceSnapshotId, Timestamp,
};

/// Related changes reviewed together around one contract or behavior.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewUnit {
    pub id: ReviewUnitId,
    pub title: String,
    /// Where each file is reported: its new path, or old path when deleted. A renamed file's
    /// old path is still part of its identity in the diff manifest.
    pub paths: Vec<RepoPath>,
    /// Routing hints from the planner; not evidence of a defect.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub risk_hints: Vec<RiskHint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RiskHint {
    pub level: RiskLevel,
    /// Stable code such as `MIGRATION` or `CI_CONFIG`.
    pub code: String,
    pub path: RepoPath,
}

/// A path left out of reading or review, with the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PathGap {
    pub path: RepoPath,
    pub reason: String,
}

/// Fixed before discovery; may only grow through a new revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScopeManifest {
    pub revision: u32,
    pub units: Vec<ReviewUnit>,
    pub required_obligation_ids: Vec<ObligationId>,
    pub requested_profiles: Vec<String>,
    pub excluded: Vec<PathGap>,
}

/// Cost with explicit unknown part; an unknown charge is never recorded as zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CostSummary {
    /// Money the providers reported, or the price card computed, for settled API attempts.
    pub known: MicroUsd,
    /// List-price estimate of the attempts with complete usage; not a charge.
    pub reference_estimate: MicroUsd,
    pub unknown_cost_attempts: u32,
}

/// Model calls and spend attributed to one prompt-evaluated rule in this run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RuleUsage {
    pub rule_id: String,
    pub attempts: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Already part of `output_tokens`; never added to it.
    pub reasoning_tokens: u64,
    pub unknown_usage_attempts: u32,
    pub cost: CostSummary,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UsageSummary {
    pub model_attempts: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Already part of `output_tokens`; never added to it.
    pub reasoning_tokens: u64,
    /// Dispatched attempts whose tokens were not reported; the token sums leave them out.
    pub unknown_usage_attempts: u32,
    pub cost: CostSummary,
    pub routes: Vec<RouteUsage>,
    /// Per-rule model spend for prompt-evaluated rules; deterministic `check:` rules make zero calls.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_rule: Vec<RuleUsage>,
    /// Model answers taken from an earlier run's checkpoints: no call was made for them.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub reused_calls: u32,
    /// What those answers cost when they were made, as far as known: money this run did not
    /// spend.
    #[serde(default, skip_serializing_if = "is_free")]
    pub saved: MicroUsd,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's `skip_serializing_if` passes a reference
const fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's `skip_serializing_if` passes a reference
const fn is_free(m: &MicroUsd) -> bool {
    m.0 == 0
}

/// One model route of the run: how it bills and which caps are hard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RouteUsage {
    pub profile: String,
    pub model: String,
    pub billing: BillingKind,
    pub enforcement: Enforcement,
    pub attempts: u32,
    /// Subscription attempts settled with no reported money: they spent included quota, which
    /// is not free. Remaining quota and its reset are not reported by any connected transport.
    pub quota_attempts: u32,
    pub fixed_fee: Option<FeeShare>,
}

/// A subscription fee for one calendar month (UTC); charged to the monthly pool once, not per
/// request or run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FeeShare {
    /// `YYYY-MM`.
    pub period: String,
    pub amount: MicroUsd,
    pub allocated: MicroUsd,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Provenance {
    pub engine_version: String,
    /// Model adapters used, e.g. `fake`; a fake adapter proves the harness, not model quality.
    pub model_adapters: Vec<String>,
}

/// The language of every human-readable text a review writes (`review.language`): model
/// prose and the static text of published comments. Code, paths, ids and enum values stay as
/// they are.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ReviewLanguage {
    #[default]
    En,
    Ru,
}

impl ReviewLanguage {
    /// The instruction every model prompt carries.
    pub const fn instruction(self) -> &'static str {
        match self {
            Self::En => {
                "Write every human-readable field (titles, claims, explanations, questions, \
                 rationales, limitations and suggested actions) in English. Keep code, \
                 identifiers, file paths, ids and enum values exactly as they are."
            }
            Self::Ru => {
                "Write every human-readable field (titles, claims, explanations, questions, \
                 rationales, limitations and suggested actions) in Russian. Keep code, \
                 identifiers, file paths, ids and enum values exactly as they are, untranslated."
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewResult {
    pub schema_version: SchemaVersion,
    pub result_id: ResultId,
    pub run_id: RunId,
    pub review_revision: u64,
    pub parent_result_id: Option<ResultId>,
    pub source_snapshot_id: SourceSnapshotId,
    pub policy_snapshot_id: PolicySnapshotId,
    pub evidence_manifest_id: EvidenceManifestId,
    pub scope_manifest: ScopeManifest,
    pub execution_outcome: ExecutionOutcome,
    pub coverage: Coverage,
    pub recommendation: Recommendation,
    pub findings: Vec<Finding>,
    pub obligations: Vec<Obligation>,
    pub unresolved_questions: Vec<String>,
    pub excluded_or_unreviewed: Vec<PathGap>,
    /// Internal by default.
    #[serde(default)]
    pub rejected_candidates: Vec<Candidate>,
    /// Candidates the verifier left open (each also an `unverified candidate` question), with
    /// their anchors: the next revision tells a question it already asked by them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unresolved_candidates: Vec<Candidate>,
    /// Open findings of the rules `review.block_on` names: the check run fails on them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<FindingId>,
    pub usage_summary: UsageSummary,
    #[schemars(with = "crate::primitives::TimestampSchema")]
    pub created_at: Timestamp,
    pub provenance: Provenance,
    /// The language of the result's prose and of its publication.
    #[serde(default)]
    pub language: ReviewLanguage,
    /// Remote provider target reviewed by this run, when bound to a provider URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<ReviewTarget>,
    /// Review depth routing decision (selected mode, rationale, skipped checks and budget), when active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<ReviewRouting>,
    /// Project review trend compared with an earlier project review in the store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_history: Option<ProjectHistory>,
    /// Selection provenance, continuation state, and advisory synthesis of a `--project` model run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_review: Option<ProjectReviewMeta>,
    /// Outcomes of replaying active kept regression checks on this revision (`#362`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept_check_results: Vec<KeptCheckReplayResult>,
    /// Advisory per-criterion task requirements verification (`#363`), when `--requirements-file` was provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requirements_check: Option<RequirementsReport>,
    /// Separate counts of revised advice and confirmed regressions from earlier Sych advice (`#364`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_continuity: Option<RevisionContinuityCounts>,
}
