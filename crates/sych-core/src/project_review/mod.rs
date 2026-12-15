//! Whole-project model review: deterministic risk+breadth file selection, continuation
//! metadata (`--continue`), and advisory synthesis over verified findings and static facts.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{FindingId, GitObjectId, RepoPath, RunId, neutralize_prose};

mod select;
mod synthesis;
#[cfg(test)]
mod tests;

pub use select::{
    ScipFileSignal, SelectionInput, SelectionOutcome, StaticFileSignal, bucket_of,
    is_vendored_or_generated_path, scip_signals, select,
};
pub use synthesis::{
    PROJECT_SYNTHESIS, ProjectSynthesisDraft, SynthesisThemeDraft, synthesis_prompt,
    validate_synthesis,
};

/// Default git-history lookback window (in days before `HEAD`'s commit timestamp) used for
/// churn and fix-commit risk scoring.
pub const DEFAULT_CHURN_WINDOW_DAYS: u32 = 90;

/// Default number of files selected for model review per `--project` run.
/// Chosen by measurement across real repositories (`docs/ANALYSIS.md`) so one run covers every
/// top-level crate/module plus top-risk files and finishes cleanly inside `budgets.project`.
pub const DEFAULT_PROJECT_UNITS: usize = 8;

/// Git churn counts for a single path over the selection window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileChurn {
    pub commits: u32,
    pub fix_commits: u32,
}

/// Deterministic risk signals recorded for each selected file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelectionSignals {
    pub commits: u32,
    pub fix_commits: u32,
    pub lines: u32,
    pub static_findings: u32,
    pub fan_in: u32,
    /// `Some(true)` when a SCIP-indexed test references the file, `Some(false)` when SCIP
    /// indexed the file with no test references, `None` when no SCIP index covers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested: Option<bool>,
}

/// One file selected for model review in a project run, with its deterministic rank and reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelectedFile {
    pub path: RepoPath,
    pub blob_oid: GitObjectId,
    /// 1-based global risk rank among all eligible files in scope.
    pub rank: u32,
    /// Top-level crate, package, or module bucket this file represents.
    pub bucket: String,
    pub score: u32,
    /// `true` when picked in the breadth pass to represent its bucket; `false` when picked by
    /// remaining global risk rank.
    pub breadth_pick: bool,
    pub signals: SelectionSignals,
    /// Short explanation of why this file was selected.
    pub reason: String,
}

/// An unchanged file already reviewed in an earlier run of a `--continue` chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CarriedFile {
    pub path: RepoPath,
    pub blob_oid: GitObjectId,
    pub from_run_id: RunId,
}

/// One advisory priority theme grouping verified findings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SynthesisTheme {
    pub title: String,
    /// 1-based priority order (1 = address first).
    pub priority: u32,
    /// Verified finding IDs cited by this theme (never fabricated or unverified).
    pub finding_ids: Vec<FindingId>,
    /// Advisory recommendation: what to fix first and why.
    pub recommendation: String,
}

/// Advisory synthesis produced over verified findings and static facts (never source code).
/// Never changes `recommendation`, `coverage`, or `findings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectSynthesis {
    /// Always `true`: synthesis is advice, never a verdict or finding.
    pub advisory: bool,
    pub summary: String,
    pub themes: Vec<SynthesisTheme>,
    /// Citations dropped by the engine because they did not name a verified finding in this run.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub dropped_citations: u32,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's `skip_serializing_if` passes a reference
const fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Selection provenance, continuation state, and advisory synthesis of a `--project` model run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectReviewMeta {
    pub window_days: u32,
    pub max_units: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continued_from: Option<RunId>,
    #[serde(default)]
    pub selected: Vec<SelectedFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carried_forward: Vec<CarriedFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthesis: Option<ProjectSynthesis>,
}

impl ProjectReviewMeta {
    /// Returns a copy whose human-readable strings are redacted and control-neutralized.
    #[must_use]
    pub fn clean(&self) -> Self {
        Self {
            window_days: self.window_days,
            max_units: self.max_units,
            continued_from: self.continued_from,
            selected: self
                .selected
                .iter()
                .map(|s| SelectedFile {
                    path: s.path.clone(),
                    blob_oid: s.blob_oid.clone(),
                    rank: s.rank,
                    bucket: neutralize_prose(&s.bucket),
                    score: s.score,
                    breadth_pick: s.breadth_pick,
                    signals: s.signals,
                    reason: neutralize_prose(&s.reason),
                })
                .collect(),
            carried_forward: self.carried_forward.clone(),
            synthesis: self.synthesis.as_ref().map(|syn| ProjectSynthesis {
                advisory: syn.advisory,
                summary: neutralize_prose(&syn.summary),
                themes: syn
                    .themes
                    .iter()
                    .map(|t| SynthesisTheme {
                        title: neutralize_prose(&t.title),
                        priority: t.priority,
                        finding_ids: t.finding_ids.clone(),
                        recommendation: neutralize_prose(&t.recommendation),
                    })
                    .collect(),
                dropped_citations: syn.dropped_citations,
            }),
        }
    }
}
