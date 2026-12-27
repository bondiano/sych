//! Paired multi-revision `#364` stage-evaluation fixtures (`sych eval measure --stage revision-continuity`).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{FindingCategory, RevisionRelation};

use super::SymbolicCandidate;

/// One earlier published Sych suggestion carried into a multi-revision fixture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PriorSuggestionFixture {
    pub suggestion_id: String,
    pub review_revision: u64,
    pub category: FindingCategory,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    pub title: String,
    pub suggested_action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_url: Option<String>,
}

/// One target revision variant inside a paired multi-revision `#364` stage case (for example,
/// applying the same earlier suggestion to a read-only view vs a destructive sync job).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevisionContinuityVariant {
    pub variant_id: String,
    /// Inline HEAD source files materialized into a pinned snapshot for real verifier validation.
    pub files: BTreeMap<String, String>,
    pub candidates: Vec<SymbolicCandidate>,
    /// Expected number of confirmed findings after `validate_verdicts_with_prior`.
    pub expected_confirmed_findings: usize,
    /// Expected validated link relations across confirmed findings (`None` = unlinked finding).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected_relations: Vec<Option<RevisionRelation>>,
    /// Expected count of dropped/unlinked prior-advice claims (`unlinked_prior_claims`).
    #[serde(default)]
    pub expected_unlinked_claims: u32,
}

/// Paired multi-revision `#364` stage fixture verifying advice regression attribution,
/// grounded advice reversal, and rejection of unknown/ambiguous/foreign suggestion IDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevisionContinuityStageCase {
    pub case_id: String,
    pub language: String,
    pub prior_suggestions: Vec<PriorSuggestionFixture>,
    pub variants: Vec<RevisionContinuityVariant>,
}
