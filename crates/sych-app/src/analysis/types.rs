//! Public output, scope, and record types of the analysis engine.

use serde::Serialize;
use sych_core::analysis::{self, AssessmentRecord, Discovered};
use sych_core::broker::OpStatus;
use sych_core::config::{BillingKind, Enforcement, ReasoningEffort};
use sych_core::model::{AttemptRecord, HopRecord, RoutePlan, TaskFailure};
use sych_core::requirements::RequirementsReport;
use sych_core::runtime_decision::RuntimeDecision;
use sych_core::runtime_obs::ObservationComparison;
use sych_core::{
    Assessment, AttemptId, Candidate, Evidence, FeeShare, Finding, MicroUsd, ObligationId, RunId,
    SchemaVersion,
};

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PassStatus {
    Done,
    Failed {
        failure: TaskFailure,
    },
    Skipped {
        reason: String,
    },
    /// Cut short and done again over smaller batches; its calls are still accounted.
    Split {
        failure: TaskFailure,
    },
}

/// One planned model call and what happened to it; no prompt text.
#[derive(Debug, Clone, Serialize)]
pub struct Pass {
    pub template: String,
    /// Packets shown in the call; a discovery batch shows several.
    pub packets: Vec<usize>,
    pub obligation_id: Option<ObligationId>,
    /// Prompt-evaluated rule IDs (`Rule::id`) this pass spent model calls on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_ids: Vec<String>,
    pub status: PassStatus,
    pub attempt_ids: Vec<AttemptId>,
    /// The parent run whose checkpoint answered; no call was made.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reused_from: Option<RunId>,
    /// What the reused answer's call cost when it was made, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved: Option<MicroUsd>,
    /// Why the accepted answer was not checkpointed; a successor asks again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AskAnswer {
    pub packet: usize,
    pub question: String,
    pub operation: analysis::AskOperation,
    pub status: Option<OpStatus>,
    pub refs: usize,
    pub limitations: Vec<String>,
}

/// One profile the run's plan may dispatch to.
#[derive(Debug, Clone, Serialize)]
pub struct PlannedRoute {
    pub profile: String,
    pub model: String,
    /// Profile settings sent with each request; the app fills them from the resolved profile.
    pub reasoning_effort: Option<ReasoningEffort>,
    pub upstreams: Vec<String>,
    pub billing: BillingKind,
    pub enforcement: Enforcement,
    /// The subscription fee of the month the run fell in; API routes have none.
    pub fixed_fee: Option<FeeShare>,
}

/// The `analysis` artifact: routes, passes, accepted and refused model output, attempts.
#[derive(Debug, Clone, Serialize)]
pub struct AnalysisRecord {
    pub schema_version: SchemaVersion,
    /// Chains per role and their revision, fixed for the run.
    pub plan: RoutePlan,
    /// The resolved profiles of the plan, primary of the reviewer first.
    pub routes: Vec<PlannedRoute>,
    pub passes: Vec<Pass>,
    pub assessments: Vec<AssessmentRecord>,
    pub discovered: Vec<Discovered>,
    pub answers: Vec<AskAnswer>,
    pub candidates: Vec<Candidate>,
    pub attempts: Vec<AttemptRecord>,
    /// Every profile each task visited, with why it moved on or stopped.
    pub hops: Vec<HopRecord>,
}

pub struct Outcome {
    pub assessments: Vec<Assessment>,
    pub candidates: Vec<Candidate>,
    pub findings: Vec<Finding>,
    pub record: AnalysisRecord,
    /// A budget, deadline, attempt or output limit stopped some pass.
    pub limit_reached: bool,
    /// Failed passes and dropped model output, for the result's unresolved questions.
    pub gaps: Vec<String>,
    /// Open model questions: reported, but they do not lower coverage.
    pub questions: Vec<String>,
    /// Additional head-bound evidence generated during analysis (e.g. opt-in isolated invariant checks).
    pub extra_evidence: Vec<Evidence>,
    /// Multi-round runtime stability decisions generated during analysis.
    pub extra_decisions: Vec<RuntimeDecision>,
    /// Structured runtime observation comparisons generated during analysis.
    pub extra_comparisons: Vec<ObservationComparison>,
    /// Advisory per-criterion task requirements verification report (`#363`), when requested.
    pub requirements_check: Option<RequirementsReport>,
}

/// Whether discovery runs on every review unit or only on batches carrying prompt rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveryScope {
    AllUnits,
    PromptRulesOnly,
}

/// Whether the model passes are reviewing a change diff or existing project code.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReviewScope {
    #[default]
    Change,
    Project,
}

/// Whether the reviewed head originates from a fork (targeted execution is always refused).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HeadFork {
    #[default]
    SameRepo,
    Fork,
}

impl HeadFork {
    #[must_use]
    pub const fn from_bool(fork: bool) -> Self {
        if fork { Self::Fork } else { Self::SameRepo }
    }

    #[must_use]
    pub const fn is_fork(self) -> bool {
        matches!(self, Self::Fork)
    }
}
