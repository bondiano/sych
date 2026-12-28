//! Deduplication and overlapping-finding consolidation for verified candidates.

use std::cmp::Reverse;

use super::super::aggregation::merge_provenance;
use super::overlaps;
use crate::invariants::{InvariantLink, InvariantVerificationKind};
use crate::{AlsoFinding, Finding, FindingCategory};

fn merge_invariant(target: &mut Option<InvariantLink>, incoming: Option<InvariantLink>) {
    let Some(dup_inv) = incoming else {
        return;
    };
    match target {
        None => *target = Some(dup_inv),
        Some(prim_inv)
            if dup_inv.verification_kind == InvariantVerificationKind::ExecutedRegression
                && prim_inv.verification_kind != InvariantVerificationKind::ExecutedRegression =>
        {
            *prim_inv = dup_inv;
        }
        Some(_) => {}
    }
}

/// Merges a confirmed duplicate candidate's provenance, rules, and evidence into `primary`
/// without repeating identical prose inside `Finding.also`.
pub(super) fn absorb_duplicate(primary: &mut Finding, duplicate: Finding) {
    merge_provenance(&mut primary.proposed_by, &duplicate.proposed_by);
    let correctness = |c| matches!(c, FindingCategory::Defect | FindingCategory::RuleViolation);
    if primary.rule_id.is_none()
        && (correctness(duplicate.category) || !correctness(primary.category))
    {
        primary.rule_id = duplicate.rule_id;
    }

    for oid in duplicate.obligation_ids {
        if !primary.obligation_ids.contains(&oid) {
            primary.obligation_ids.push(oid);
        }
    }

    for eid in duplicate.evidence_ids {
        if !primary.evidence_ids.contains(&eid) {
            primary.evidence_ids.push(eid);
        }
    }

    if duplicate.severity > primary.severity {
        primary.severity = duplicate.severity;
    }

    if primary.suggested_change.is_none() {
        primary.suggested_change = duplicate.suggested_change;
    }

    if primary.revision_link.is_none() {
        primary.revision_link = duplicate.revision_link;
    }

    merge_invariant(&mut primary.invariant, duplicate.invariant);
}

/// One finding per location: confirmed findings whose anchors overlap are reported once, by
/// the most severe. Overlapping lines do not make two claims one, so each absorbed finding's
/// claim, conditions, consequence and anchors are kept in its `also`, and its rule and evidence
/// ids join the kept finding.
pub fn merge_overlapping(mut findings: Vec<Finding>) -> Vec<Finding> {
    findings.sort_by_key(|f| Reverse(f.severity));
    let mut kept: Vec<Finding> = Vec::new();
    for f in findings {
        let same = kept.iter_mut().find(|k| {
            k.anchors
                .iter()
                .any(|a| f.anchors.iter().any(|b| overlaps(a, b)))
        });
        match same {
            Some(k) => {
                k.also.push(AlsoFinding {
                    category: f.category,
                    severity: f.severity,
                    title: f.title,
                    explanation: f.explanation,
                    triggering_conditions: f.triggering_conditions,
                    consequence: f.consequence,
                    anchors: f.anchors,
                });
                k.also.extend(f.also);
                // A waiver of the kept finding must not hide an absorbed one's rule.
                let correctness =
                    |c| matches!(c, FindingCategory::Defect | FindingCategory::RuleViolation);
                if k.rule_id.is_none() && (correctness(f.category) || !correctness(k.category)) {
                    k.rule_id = f.rule_id;
                }

                for id in f.obligation_ids {
                    if !k.obligation_ids.contains(&id) {
                        k.obligation_ids.push(id);
                    }
                }

                for id in f.evidence_ids {
                    if !k.evidence_ids.contains(&id) {
                        k.evidence_ids.push(id);
                    }
                }

                if k.revision_link.is_none() {
                    k.revision_link = f.revision_link;
                }

                merge_invariant(&mut k.invariant, f.invariant);
            }
            None => kept.push(f),
        }
    }
    kept
}
