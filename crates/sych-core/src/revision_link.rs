//! Cross-revision advice continuity contracts (`#364`): links a confirmed finding to an earlier
//! Sych suggestion on the same pull request when Sych revises earlier advice or traces a
//! regression caused by applying it.
//!
//! Relationship metadata stays strictly separate from `severity`, `support`, and `lifecycle`.
//! Trusted provenance (`prior_finding_id`, `prior_run_id`, `prior_review_revision`,
//! `prior_fingerprint`, `prior_comment_id`, `prior_comment_url`) is populated exclusively by the
//! engine from stored prior runs and publication objects, never from model text.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    CodeRef, Finding, FindingCategory, FindingId, Lifecycle, Redactor, RunId, Sha256Digest,
    SourceSide, Support, neutralize_prose,
};

/// Limitation prefix added when a model proposed a prior-advice link that failed validation
/// (unknown, ambiguous, foreign, or untraced), while retaining the independently verified finding.
pub const UNLINKED_PRIOR_PREFIX: &str = "engine: prior-advice link dropped:";

/// Trusted prior suggestion snapshot handed to [`validate_revision_link`] from stored earlier runs
/// of THIS pull request.
#[derive(Debug, Clone, Copy)]
pub struct PriorSuggestionRef<'a> {
    pub suggestion_id: &'a str,
    pub finding_id: Option<FindingId>,
    pub run_id: Option<RunId>,
    pub review_revision: Option<u64>,
    pub fingerprint: Option<&'a Sha256Digest>,
    pub title: &'a str,
    pub suggested_action: &'a str,
    pub comment_id: Option<&'a str>,
    pub comment_url: Option<&'a str>,
}

/// Deterministic failure returned by [`validate_revision_link`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevisionLinkRejection {
    /// Drop the ungrounded link and retain the independently verified finding with a limitation.
    DropLink(String),
    /// Reject confirmation of a pure advice reversal that lacks a concrete reason on HEAD.
    RejectReversal(String),
}

/// Validates a model's [`PriorAdviceClaim`] strictly against `prior_suggestions` from THIS PR.
///
/// Rules:
/// - `UNRELATED` produces `Ok(None)`.
/// - Unknown, empty, foreign (absent from `prior_suggestions`), or ambiguous (>1 matching entry)
///   suggestion IDs can never create a link (`DropLink`, retaining any independently verified defect).
/// - `ADVICE_REGRESSION` requires a non-empty reason AND a traced causal chain
///   (`Support::ExecutedCounterexample` or `Support::StaticTrace` with at least 2 anchors).
/// - `ADVICE_REVISION` requires a non-empty reason AND at least one `SourceSide::Head` anchor;
///   pure `Nit`/`Improvement` advice reversals without one are rejected (`RejectReversal`), while
///   verified `Defect`/`RuleViolation` findings drop only the ungrounded link (`DropLink`).
/// - All provenance fields (`prior_finding_id`, `prior_run_id`, `prior_review_revision`,
///   `prior_fingerprint`, `prior_title`, `prior_suggested_action`, `prior_comment_id`,
///   `prior_comment_url`) come strictly from the trusted `PriorSuggestionRef`, never model text.
pub fn validate_revision_link(
    claim: &PriorAdviceClaim,
    category: FindingCategory,
    support: Support,
    anchors: &[CodeRef],
    prior_suggestions: &[PriorSuggestionRef<'_>],
) -> Result<Option<RevisionLink>, RevisionLinkRejection> {
    if claim.relation == RevisionRelation::Unrelated {
        return Ok(None);
    }

    let Some(raw_id) = claim
        .prior_suggestion_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(RevisionLinkRejection::DropLink(
            "missing prior_suggestion_id".into(),
        ));
    };

    let candidates: Vec<&PriorSuggestionRef<'_>> = prior_suggestions
        .iter()
        .filter(|p| p.suggestion_id == raw_id)
        .collect();
    let matched = match candidates.as_slice() {
        [one] => *one,
        [] => {
            return Err(RevisionLinkRejection::DropLink(format!(
                "unknown or foreign prior_suggestion_id `{raw_id}`"
            )));
        }
        _ => {
            return Err(RevisionLinkRejection::DropLink(format!(
                "ambiguous prior_suggestion_id `{raw_id}`"
            )));
        }
    };

    let reason = neutralize_prose(claim.reason.trim());
    match claim.relation {
        RevisionRelation::AdviceRegression => {
            let traced = support == Support::ExecutedCounterexample
                || (support == Support::StaticTrace && anchors.len() >= 2);
            if reason.is_empty() || !traced {
                return Err(RevisionLinkRejection::DropLink(
                    "ADVICE_REGRESSION requires a concrete causal trace \
                     (STATIC_TRACE with >= 2 anchors or EXECUTED_COUNTEREXAMPLE) and reason"
                        .into(),
                ));
            }
        }
        RevisionRelation::AdviceRevision => {
            let has_head_anchor = anchors.iter().any(|a| a.side == SourceSide::Head);
            if reason.is_empty() || !has_head_anchor {
                let msg = "ADVICE_REVERSAL_WITHOUT_REASON: reversing earlier advice requires a \
                           concrete reason and HEAD anchor"
                    .to_owned();
                if matches!(
                    category,
                    FindingCategory::Nit | FindingCategory::Improvement
                ) {
                    return Err(RevisionLinkRejection::RejectReversal(msg));
                }

                return Err(RevisionLinkRejection::DropLink(msg));
            }
        }
        RevisionRelation::RepeatedOccurrence | RevisionRelation::NewOccurrenceElsewhere => {}
        RevisionRelation::Unrelated => unreachable!(),
    }

    Ok(Some(RevisionLink {
        relation: claim.relation,
        prior_finding_id: matched.finding_id,
        prior_run_id: matched.run_id,
        prior_review_revision: matched.review_revision,
        prior_fingerprint: matched.fingerprint.cloned(),
        prior_title: (!matched.title.trim().is_empty()).then(|| matched.title.to_owned()),
        prior_suggested_action: (!matched.suggested_action.trim().is_empty())
            .then(|| matched.suggested_action.to_owned()),
        prior_comment_id: matched.comment_id.map(str::to_owned),
        prior_comment_url: matched
            .comment_url
            .filter(|u| is_safe_http_url(u))
            .map(str::to_owned),
        reason,
    }))
}

/// Classification of how a current finding relates to previously published Sych advice on this PR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RevisionRelation {
    /// Same finding repeating from an earlier revision (deduplicated on publication).
    RepeatedOccurrence,
    /// Same class of issue newly appearing at another location nearby or elsewhere.
    NewOccurrenceElsewhere,
    /// Explicit revision or reversal of an earlier Sych suggestion backed by concrete HEAD evidence.
    AdviceRevision,
    /// Defect introduced by applying an earlier Sych suggestion, backed by a causal trace.
    AdviceRegression,
    /// Independent finding unrelated to earlier Sych advice.
    Unrelated,
}

impl RevisionRelation {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RepeatedOccurrence => "REPEATED_OCCURRENCE",
            Self::NewOccurrenceElsewhere => "NEW_OCCURRENCE_ELSEWHERE",
            Self::AdviceRevision => "ADVICE_REVISION",
            Self::AdviceRegression => "ADVICE_REGRESSION",
            Self::Unrelated => "UNRELATED",
        }
    }

    /// Whether this relation carries an explicit link to an earlier Sych suggestion.
    #[must_use]
    pub const fn is_linked(self) -> bool {
        !matches!(self, Self::Unrelated)
    }
}

/// Model-proposed claim tying a verified candidate to a prior Sych suggestion shown in context.
///
/// Always validated deterministically against the exact handed-out prior suggestions of THIS PR
/// before becoming a [`RevisionLink`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PriorAdviceClaim {
    pub relation: RevisionRelation,
    /// Stable suggestion id shown in the prior-revision block (e.g. `rev1-a1b2c3d4`); null when
    /// `relation` is `UNRELATED`.
    #[schemars(required, extend("type" = ["string", "null"]))]
    pub prior_suggestion_id: Option<String>,
    /// Concise explanation of the concrete HEAD evidence that changed the conclusion or traced
    /// the downstream failure from applying the earlier advice.
    pub reason: String,
}

/// Engine-validated provenance linking a finding to an earlier Sych suggestion on the same PR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevisionLink {
    pub relation: RevisionRelation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_finding_id: Option<FindingId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_run_id: Option<RunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_review_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_fingerprint: Option<Sha256Digest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_suggested_action: Option<String>,
    /// Numeric or provider-scoped comment id from `publication_objects.remote_id`, when published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_comment_id: Option<String>,
    /// Engine-constructed HTTPS link to the earlier published comment, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_comment_url: Option<String>,
    /// Concise explanation of the new HEAD evidence that changed the conclusion or traced the defect.
    pub reason: String,
}

impl RevisionLink {
    /// Returns a control-neutral, redacted copy safe for reports, handoff briefs, and APIs.
    #[must_use]
    pub fn clean(&self, redactor: &Redactor) -> Self {
        let clean_text = |s: &str| neutralize_prose(&redactor.redact(s));
        Self {
            relation: self.relation,
            prior_finding_id: self.prior_finding_id,
            prior_run_id: self.prior_run_id,
            prior_review_revision: self.prior_review_revision,
            prior_fingerprint: self.prior_fingerprint.clone(),
            prior_title: self.prior_title.as_deref().map(clean_text),
            prior_suggested_action: self.prior_suggested_action.as_deref().map(clean_text),
            prior_comment_id: self.prior_comment_id.as_deref().map(clean_text),
            prior_comment_url: self
                .prior_comment_url
                .as_deref()
                .filter(|u| is_safe_http_url(u))
                .map(str::to_owned),
            reason: clean_text(&self.reason),
        }
    }
}

/// Separate counts of advice revisions and confirmed regressions caused by applying earlier advice.
/// Computed deterministically from `ReviewResult.findings`, so replaying publication never
/// double-counts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevisionContinuityCounts {
    pub advice_revisions: u32,
    pub confirmed_advice_regressions: u32,
    #[serde(default)]
    pub new_occurrences_elsewhere: u32,
    #[serde(default)]
    pub unlinked_prior_claims: u32,
}

impl RevisionContinuityCounts {
    /// Derives counts directly from `findings`, inferring `unlinked_prior_claims` from
    /// [`UNLINKED_PRIOR_PREFIX`] limitation notes so publication replay never double-counts.
    #[must_use]
    pub fn from_findings_auto(findings: &[Finding]) -> Option<Self> {
        let unlinked = u32::try_from(
            findings
                .iter()
                .filter(|f| {
                    f.lifecycle != Lifecycle::Dismissed
                        && f.limitations
                            .iter()
                            .any(|l| l.starts_with(UNLINKED_PRIOR_PREFIX))
                })
                .count(),
        )
        .unwrap_or(u32::MAX);
        Self::from_findings(findings, unlinked)
    }

    /// Derives counts from `findings` plus dropped/unlinked prior-advice claims. Returns `None`
    /// when all counters are zero so reviews with no prior-advice links serialize unchanged.
    #[must_use]
    pub fn from_findings(findings: &[Finding], unlinked_prior_claims: u32) -> Option<Self> {
        let mut counts = Self {
            unlinked_prior_claims,
            ..Self::default()
        };
        for f in findings {
            if f.lifecycle == Lifecycle::Dismissed {
                continue;
            }

            let Some(link) = &f.revision_link else {
                continue;
            };
            match link.relation {
                RevisionRelation::AdviceRevision => {
                    counts.advice_revisions = counts.advice_revisions.saturating_add(1);
                }
                RevisionRelation::AdviceRegression => {
                    counts.confirmed_advice_regressions =
                        counts.confirmed_advice_regressions.saturating_add(1);
                }
                RevisionRelation::NewOccurrenceElsewhere => {
                    counts.new_occurrences_elsewhere =
                        counts.new_occurrences_elsewhere.saturating_add(1);
                }
                RevisionRelation::RepeatedOccurrence | RevisionRelation::Unrelated => {}
            }
        }
        (!counts.is_empty()).then_some(counts)
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.advice_revisions == 0
            && self.confirmed_advice_regressions == 0
            && self.new_occurrences_elsewhere == 0
            && self.unlinked_prior_claims == 0
    }
}

fn is_safe_http_url(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://"))
        && !url
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '(' | ')' | '<' | '>'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CodeRef, FindingCategory, GitHashAlgorithm, GitObjectId, Severity, SourceSide,
        SourceSnapshotId, Support, sha256,
    };

    fn sample_finding(link: Option<RevisionLink>, lifecycle: Lifecycle) -> Finding {
        Finding {
            id: FindingId::new_v7(),
            category: FindingCategory::Defect,
            severity: Severity::High,
            support: Support::StaticTrace,
            title: "Sync job deletes rows when fallback returns empty list".into(),
            explanation: "Empty list causes full deletion".into(),
            triggering_conditions: vec!["upstream timeout".into()],
            consequence: "deletes active records".into(),
            anchors: vec![CodeRef {
                snapshot_id: SourceSnapshotId(sha256(b"snap")),
                side: SourceSide::Head,
                path: "src/sync.rs".parse().expect("path"),
                blob_oid: GitObjectId::new(
                    GitHashAlgorithm::Sha1,
                    "1111111111111111111111111111111111111111",
                )
                .expect("oid"),
                start_line: 10,
                end_line: 15,
                content_sha256: sha256(b"sync"),
            }],
            evidence_ids: Vec::new(),
            rule_id: None,
            obligation_ids: Vec::new(),
            suggested_action: "Return an error on outage instead of an empty list".into(),
            validation_expectation: "Test outage does not delete records".into(),
            fingerprint: sha256(b"fp-sync"),
            predecessor_finding_id: None,
            lifecycle,
            scope: "unit-1".into(),
            limitations: Vec::new(),
            suggested_change: None,
            also: Vec::new(),
            proposed_by: Vec::new(),
            invariant: None,
            kept_check: None,
            revision_link: link,
        }
    }

    #[test]
    fn clean_redacts_secrets_and_drops_unsafe_urls() {
        let link = RevisionLink {
            relation: RevisionRelation::AdviceRegression,
            prior_finding_id: Some(FindingId::new_v7()),
            prior_run_id: Some(RunId::new_v7()),
            prior_review_revision: Some(1),
            prior_fingerprint: Some(sha256(b"prior")),
            prior_title: Some("Return empty list\u{202e} on timeout".into()),
            prior_suggested_action: Some("Use token=ghp_0123456789abcdefABCDEF0123456789ab".into()),
            prior_comment_id: Some("991".into()),
            prior_comment_url: Some("javascript:alert(1)".into()),
            reason: "Sync loop deletes all entries absent from the empty list".into(),
        };
        let cleaned = link.clean(Redactor::builtin());
        assert_eq!(cleaned.prior_comment_url, None);
        assert!(
            !cleaned
                .prior_title
                .as_deref()
                .unwrap_or_default()
                .contains('\u{202e}')
        );
        assert!(
            cleaned
                .prior_suggested_action
                .as_deref()
                .unwrap_or_default()
                .contains("[REDACTED]")
        );
    }

    #[test]
    fn continuity_counts_revisions_and_regressions_separately_and_skips_dismissed() {
        let reg = RevisionLink {
            relation: RevisionRelation::AdviceRegression,
            prior_finding_id: None,
            prior_run_id: None,
            prior_review_revision: Some(1),
            prior_fingerprint: None,
            prior_title: Some("Return empty list".into()),
            prior_suggested_action: None,
            prior_comment_id: None,
            prior_comment_url: Some("https://github.com/acme/repo/pull/1#discussion_r10".into()),
            reason: "Deletes all items in sync job".into(),
        };
        let rev = RevisionLink {
            relation: RevisionRelation::AdviceRevision,
            ..reg.clone()
        };
        let findings = vec![
            sample_finding(Some(reg.clone()), Lifecycle::Open),
            sample_finding(Some(rev), Lifecycle::Open),
            sample_finding(Some(reg), Lifecycle::Dismissed),
        ];
        let counts = RevisionContinuityCounts::from_findings(&findings, 1).expect("counts");
        assert_eq!(counts.confirmed_advice_regressions, 1);
        assert_eq!(counts.advice_revisions, 1);
        assert_eq!(counts.unlinked_prior_claims, 1);
        assert_eq!(RevisionContinuityCounts::from_findings(&[], 0), None);
    }
}
