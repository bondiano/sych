//! Projection sanitization and count aggregation helpers for [`ReportView`](super::ReportView).

use std::cmp::Reverse;
use std::collections::BTreeMap;

use super::{ReportCount, ReviewTarget, category_order, prose, prose_list};
use crate::architecture::PICTURE;
use crate::{Finding, Obligation, ObligationStatus, ReviewRouting, SkippedCheck};

pub(super) fn extract_picture(explanation: &str) -> Option<String> {
    let (_, rest) = explanation.split_once(PICTURE)?;
    let trimmed = rest.trim_end().trim_end_matches('`').trim_end();
    (!trimmed.is_empty()).then(|| prose(trimmed))
}

pub(super) fn counts(findings: &[Finding]) -> Vec<ReportCount> {
    let mut counts = BTreeMap::new();
    for finding in findings {
        let key = (Reverse(finding.severity), category_order(finding.category));
        let row = counts.entry(key).or_insert(ReportCount {
            severity: finding.severity,
            category: finding.category,
            count: 0,
        });
        row.count += 1;
    }
    counts.into_values().collect()
}

pub(super) fn clean_target(target: &ReviewTarget) -> ReviewTarget {
    ReviewTarget {
        provider: target.provider,
        base_url: prose(&target.base_url),
        repository: prose(&target.repository),
        url: prose(&target.url),
        pull_request: target.pull_request,
        pull_request_status: target.pull_request_status,
        fork: target.fork,
        intent: target.intent.as_deref().map(prose),
    }
}

pub(super) fn clean_routing(routing: &ReviewRouting) -> ReviewRouting {
    ReviewRouting {
        selected_mode: routing.selected_mode,
        requested_mode: routing.requested_mode,
        reason: prose(&routing.reason),
        target_branch: routing.target_branch.as_deref().map(prose),
        head_branch: routing.head_branch.as_deref().map(prose),
        matched_branch_rule: routing.matched_branch_rule.as_deref().map(prose),
        matched_change_classes: routing.matched_change_classes.clone(),
        escalated: routing.escalated,
        budget_exhausted: routing.budget_exhausted,
        verification_fallback: routing.verification_fallback,
        effective_budget: routing.effective_budget,
        skipped_checks: routing
            .skipped_checks
            .iter()
            .map(|s| SkippedCheck {
                check: prose(&s.check),
                reason: prose(&s.reason),
                degraded: s.degraded,
            })
            .collect(),
    }
}

pub(super) fn clean_obligation(ob: &Obligation) -> Obligation {
    let mut cleaned = ob.clone();
    cleaned.rule_id = prose(&ob.rule_id);
    cleaned.question = prose(&ob.question);
    cleaned.acceptance_criterion = prose(&ob.acceptance_criterion);
    cleaned.limitations = prose_list(&ob.limitations);
    cleaned.status = match &ob.status {
        ObligationStatus::Unknown {
            reason_code,
            next_evidence_needed,
        } => ObligationStatus::Unknown {
            reason_code: prose(reason_code),
            next_evidence_needed: prose(next_evidence_needed),
        },
        ObligationStatus::NotApplicable { basis } => ObligationStatus::NotApplicable {
            basis: prose(basis),
        },
        other => other.clone(),
    };
    cleaned
}
