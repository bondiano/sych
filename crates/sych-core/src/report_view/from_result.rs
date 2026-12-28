//! Conversions from [`ReviewResult`] and [`Finding`] into portable [`ReportView`] types.

use super::clean::{clean_obligation, clean_routing, clean_target, counts, extract_picture};
use super::{
    ReportAnchor, ReportFinding, ReportGaps, ReportHeader, ReportUnknown, ReportUnresolved,
    ReportView, links, ordered_findings, prose, prose_list,
};
use crate::invariants::InvariantLink;
use crate::kept_checks::KeptCheckOrigin;
use crate::{
    AlsoFinding, Finding, ObligationStatus, PathGap, ProjectHistory, ProjectReviewMeta, Provenance,
    Redactor, ReviewResult, SchemaVersion, SourceSnapshot, VerificationStatus,
};

fn related(finding: &AlsoFinding) -> AlsoFinding {
    AlsoFinding {
        category: finding.category,
        severity: finding.severity,
        title: prose(&finding.title),
        explanation: prose(&finding.explanation),
        triggering_conditions: prose_list(&finding.triggering_conditions),
        consequence: prose(&finding.consequence),
        anchors: finding.anchors.clone(),
    }
}

impl From<&Finding> for ReportFinding {
    fn from(finding: &Finding) -> Self {
        let explanation = prose(&finding.explanation);
        let picture = extract_picture(&finding.explanation);
        Self {
            id: finding.id,
            category: finding.category,
            severity: finding.severity,
            lifecycle: finding.lifecycle,
            verification_status: VerificationStatus::Confirmed,
            support: finding.support,
            title: prose(&finding.title),
            explanation,
            picture,
            triggering_conditions: prose_list(&finding.triggering_conditions),
            consequence: prose(&finding.consequence),
            anchors: finding
                .anchors
                .iter()
                .map(|reference| ReportAnchor {
                    reference: reference.clone(),
                    excerpt: None,
                    diff: None,
                })
                .collect(),
            also: finding.also.iter().map(related).collect(),
            suggested_action: prose(&finding.suggested_action),
            validation_expectation: prose(&finding.validation_expectation),
            limitations: prose_list(&finding.limitations),
            rule_id: finding.rule_id.as_ref().map(|id| prose(id)),
            remediation: None,
            suggested_patch: None,
            fix_note: None,
            history_status: None,
            invariant: finding.invariant.as_ref().map(InvariantLink::clean),
            kept_check: finding.kept_check.as_ref().map(KeptCheckOrigin::clean),
            revision_link: finding
                .revision_link
                .as_ref()
                .map(|l| l.clean(Redactor::builtin())),
        }
    }
}

impl From<&ReviewResult> for ReportGaps {
    fn from(result: &ReviewResult) -> Self {
        let unknown_obligations = result
            .obligations
            .iter()
            .filter_map(|obligation| {
                let ObligationStatus::Unknown {
                    reason_code,
                    next_evidence_needed,
                } = &obligation.status
                else {
                    return None;
                };
                Some(ReportUnknown {
                    id: obligation.id,
                    rule_id: prose(&obligation.rule_id),
                    question: prose(&obligation.question),
                    required: obligation.required,
                    reason_code: prose(reason_code),
                    next_evidence_needed: prose(next_evidence_needed),
                })
            })
            .collect();
        Self {
            unknown_obligations,
            paths: result
                .excluded_or_unreviewed
                .iter()
                .map(|gap| PathGap {
                    path: gap.path.clone(),
                    reason: prose(&gap.reason),
                })
                .collect(),
            open_questions: prose_list(&result.unresolved_questions),
            unresolved_candidates: result
                .unresolved_candidates
                .iter()
                .map(|candidate| ReportUnresolved {
                    id: candidate.id,
                    verification_status: candidate.verification_status,
                    limitations: prose_list(&candidate.limitations),
                    invariant: candidate.invariant.as_ref().map(InvariantLink::clean),
                })
                .collect(),
        }
    }
}

impl ReportView {
    /// Builds the report metadata. The caller fills source material from the pinned snapshot.
    pub fn from_result(result: &ReviewResult, snapshot: Option<&SourceSnapshot>) -> Self {
        let mut scope = result.scope_manifest.clone();
        for unit in &mut scope.units {
            unit.title = prose(&unit.title);
        }
        for gap in &mut scope.excluded {
            gap.reason = prose(&gap.reason);
        }

        Self {
            schema_version: SchemaVersion,
            header: ReportHeader {
                run_id: result.run_id,
                result_id: result.result_id,
                review_revision: result.review_revision,
                snapshot: snapshot.cloned(),
                target: result.target.as_ref().map(clean_target),
                routing: result.routing.as_ref().map(clean_routing),
                code_links: links::code_links_for(result.target.as_ref(), snapshot),
                recommendation: result.recommendation,
                coverage: result.coverage,
                execution_outcome: result.execution_outcome,
                counts: counts(&result.findings),
                usage: result.usage_summary.clone(),
                language: result.language,
                created_at: result.created_at,
                provenance: Provenance {
                    engine_version: prose(&result.provenance.engine_version),
                    model_adapters: prose_list(&result.provenance.model_adapters),
                },
                scope,
            },
            findings: ordered_findings(&result.findings)
                .into_iter()
                .map(|finding| {
                    let mut view = ReportFinding::from(finding);
                    view.history_status = result
                        .project_history
                        .as_ref()
                        .and_then(|h| h.status_of(finding));
                    view
                })
                .collect(),
            gaps: ReportGaps::from(result),
            fixes_patch: None,
            architecture: Vec::new(),
            obligations: result.obligations.iter().map(clean_obligation).collect(),
            policy: None,
            evidence: Vec::new(),
            project_history: result.project_history.as_ref().map(ProjectHistory::clean),
            project_review: result.project_review.as_ref().map(ProjectReviewMeta::clean),
            runtime_comparisons: Vec::new(),
            runtime_decisions: Vec::new(),
            kept_check_results: result
                .kept_check_results
                .iter()
                .map(|r| r.clean(Redactor::builtin()))
                .collect(),
            requirements_check: result
                .requirements_check
                .as_ref()
                .map(|r| r.clean(Redactor::builtin())),
            revision_continuity: result.revision_continuity.clone(),
            deploy_context: None,
        }
    }
}
