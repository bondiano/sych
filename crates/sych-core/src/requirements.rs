//! Explicit task requirements checking (`#363`): parses an operator-supplied Markdown checklist
//! or numbered criteria file (`--requirements-file task.md`) as low-trust data, builds bounded
//! review prompts with hash-fenced data blocks, and deterministically validates every citation
//! and status (`MET`, `PARTIAL`, `MISSING`, `CHECK_MANUALLY`).

mod parse;
mod prompt;
mod runtime;
#[cfg(test)]
mod tests;
mod validate;

use std::ops::Not;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{CodeRef, EvidenceId, Redactor, SchemaVersion, Sha256Digest, neutralize_prose};

pub use parse::parse_requirements_markdown;
pub use prompt::{
    REQUIREMENTS_FOLLOWUP, REQUIREMENTS_PASS, REQUIREMENTS_SCHEMA, RequirementItemDraft,
    RequirementsDraft, requirements_followup_prompt, requirements_prompt,
};
pub use runtime::{
    ExpectationRole, FieldExpectationOutcome, RequirementRuntimeOutcome, RequirementRuntimeVerdict,
};
pub use validate::{
    REASON_BUDGET_EXHAUSTED, REASON_CONTEXT_TRUNCATED, REASON_EVIDENCE_UNAVAILABLE,
    REASON_MODEL_UNAVAILABLE, REASON_OMITTED_BY_MODEL, REASON_UNVALIDATED_CITATION,
    ValidationFlags, merge_followup_draft, validate_requirements_draft,
};

/// Hard file size cap for `--requirements-file` (64 KiB).
pub const MAX_REQUIREMENTS_FILE_BYTES: usize = 65_536;
/// Maximum displayed character budget for parsed requirements criteria in prompts.
pub const MAX_REQUIREMENTS_CHARS: usize = 16_000;
/// Maximum number of individual criteria evaluated from a single requirements file.
pub const MAX_REQUIREMENTS_CRITERIA: usize = 50;

/// 1-based inclusive source line range inside the requirements Markdown file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct LineRange {
    pub start: u32,
    pub end: u32,
}

impl LineRange {
    /// Formats `L3` for a single line or `L3-L5` for a multi-line criterion.
    #[must_use]
    pub fn display(self) -> String {
        if self.start == self.end {
            format!("L{}", self.start)
        } else {
            format!("L{}-L{}", self.start, self.end)
        }
    }
}

/// One parsed acceptance criterion from `--requirements-file`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RequirementCriterion {
    /// Stable source-order identifier (`REQ-1`, `REQ-2`, ...).
    pub id: String,
    pub source_lines: LineRange,
    pub text: String,
}

/// Parsed, control-stripped, pre-redacted task requirements document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RequirementsDocument {
    /// Operator-supplied display label (file basename or relative path), neutralized.
    pub source_label: String,
    /// SHA-256 of the full normalized, redacted requirements document computed BEFORE truncation.
    pub document_sha256: Sha256Digest,
    /// Total criteria discovered in the file before any truncation cap.
    pub total_criteria_found: usize,
    pub criteria: Vec<RequirementCriterion>,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncation_note: Option<String>,
}

/// Machine-readable assessment status of one explicit task requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RequirementStatus {
    Met,
    Partial,
    Missing,
    CheckManually,
}

impl RequirementStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Met => "MET",
            Self::Partial => "PARTIAL",
            Self::Missing => "MISSING",
            Self::CheckManually => "CHECK_MANUALLY",
        }
    }
}

/// Evidence-backed assessment of one parsed task requirement criterion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RequirementAssessmentRow {
    pub criterion_id: String,
    pub source_lines: LineRange,
    pub text: String,
    pub status: RequirementStatus,
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anchors: Vec<CodeRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_ids: Vec<EvidenceId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_question: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_reason: Option<String>,
    /// Optional advisory runtime verification outcome derived by the `#370` head-blind oracle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_check: Option<RequirementRuntimeOutcome>,
}

impl RequirementAssessmentRow {
    /// Returns a control-neutral, redacted copy safe for durable storage and reports.
    #[must_use]
    pub fn clean(&self, redactor: &Redactor) -> Self {
        let clean_text = |s: &str| neutralize_prose(&redactor.redact(s));
        Self {
            criterion_id: neutralize_prose(&self.criterion_id),
            source_lines: self.source_lines,
            text: clean_text(&self.text),
            status: self.status,
            rationale: clean_text(&self.rationale),
            anchors: self.anchors.clone(),
            evidence_ids: self.evidence_ids.clone(),
            remaining_question: self.remaining_question.as_deref().map(clean_text),
            manual_reason: self.manual_reason.as_deref().map(clean_text),
            runtime_check: self.runtime_check.as_ref().map(|r| r.clean(redactor)),
        }
    }
}

/// Advisory per-criterion task requirements verification report attached to [`crate::ReviewResult`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RequirementsReport {
    pub schema_version: SchemaVersion,
    pub document_sha256: Sha256Digest,
    pub source_label: String,
    pub criteria_count: usize,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncation_note: Option<String>,
    pub rows: Vec<RequirementAssessmentRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dropped_citations: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<String>,
}

/// Breakdown of criterion statuses in a [`RequirementsReport`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequirementCounts {
    pub met: usize,
    pub partial: usize,
    pub missing: usize,
    pub check_manually: usize,
}

impl RequirementsReport {
    /// Counts rows by [`RequirementStatus`].
    #[must_use]
    pub fn counts(&self) -> RequirementCounts {
        let mut counts = RequirementCounts::default();
        for row in &self.rows {
            match row.status {
                RequirementStatus::Met => counts.met += 1,
                RequirementStatus::Partial => counts.partial += 1,
                RequirementStatus::Missing => counts.missing += 1,
                RequirementStatus::CheckManually => counts.check_manually += 1,
            }
        }
        counts
    }

    /// Returns a control-neutral, redacted copy safe for portable reports and UI views.
    #[must_use]
    pub fn clean(&self, redactor: &Redactor) -> Self {
        let clean_text = |s: &str| neutralize_prose(&redactor.redact(s));
        Self {
            schema_version: self.schema_version,
            document_sha256: self.document_sha256.clone(),
            source_label: clean_text(&self.source_label),
            criteria_count: self.criteria_count,
            truncated: self.truncated,
            truncation_note: self.truncation_note.as_deref().map(clean_text),
            rows: self.rows.iter().map(|r| r.clean(redactor)).collect(),
            dropped_citations: self
                .dropped_citations
                .iter()
                .map(|s| clean_text(s))
                .collect(),
            gaps: self.gaps.iter().map(|s| clean_text(s)).collect(),
        }
    }
}
