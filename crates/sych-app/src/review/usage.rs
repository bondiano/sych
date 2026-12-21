//! Token, charge, route and per-rule spend accounting for one completed analysis run.

use std::collections::BTreeMap;

use sych_core::config::BillingKind;
use sych_core::model::ChargeState;
use sych_core::{AttemptId, CostSummary, MicroUsd, RouteUsage, RuleUsage, UsageSummary};

use crate::analysis::AnalysisRecord;

/// Known tokens and money; a charge that is not settled counts as unknown, never zero.
pub(super) fn usage(record: &AnalysisRecord) -> UsageSummary {
    let attempts = &record.attempts;
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let mut usage = UsageSummary {
        model_attempts: count(attempts.len()),
        ..UsageSummary::default()
    };
    let mut quota = Vec::new();
    for a in attempts {
        if a.charge_state != ChargeState::Released && !a.usage.complete() {
            usage.unknown_usage_attempts += 1;
        }

        usage.input_tokens += a.usage.input_tokens.unwrap_or(0);
        usage.output_tokens += a.usage.output_tokens.unwrap_or(0);
        usage.reasoning_tokens += a.usage.reasoning_tokens.unwrap_or(0);
        let reference = a.reference.map_or(0, |r| r.0);
        usage.cost.reference_estimate =
            MicroUsd(usage.cost.reference_estimate.0.saturating_add(reference));
        match (a.charge_state, a.charge, a.billing) {
            (ChargeState::Settled, Some(charge), _) => {
                usage.cost.known = MicroUsd(usage.cost.known.0.saturating_add(charge.0));
            }
            (ChargeState::Settled, None, BillingKind::SubscriptionQuota) => {
                quota.push(a.profile.as_str());
            }
            (ChargeState::Released, ..) => {}
            _ => usage.cost.unknown_cost_attempts += 1,
        }
    }
    // Routes the run dispatched to; the reviewer's primary is listed even when unused.
    usage.routes = record
        .routes
        .iter()
        .enumerate()
        .filter_map(|(i, r)| {
            let used = attempts.iter().filter(|a| a.profile == r.profile).count();
            (used > 0 || i == 0).then(|| RouteUsage {
                profile: r.profile.clone(),
                model: r.model.clone(),
                billing: r.billing,
                enforcement: r.enforcement,
                attempts: count(used),
                quota_attempts: count(quota.iter().filter(|p| **p == r.profile).count()),
                fixed_fee: r.fixed_fee.clone(),
            })
        })
        .collect();
    usage.by_rule = rule_usage(record);
    let reused = record.passes.iter().filter(|p| p.reused_from.is_some());
    usage.reused_calls = count(reused.clone().count());
    usage.saved = MicroUsd(
        reused
            .filter_map(|p| p.saved)
            .fold(0, |sum, m| sum.saturating_add(m.0)),
    );
    usage
}

fn split_share(total: u64, idx: usize, len: usize) -> u64 {
    let n = u64::try_from(len).unwrap_or(1).max(1);
    let i = u64::try_from(idx).unwrap_or(0);
    total / n + u64::from(i < total % n)
}

fn rule_usage(record: &AnalysisRecord) -> Vec<RuleUsage> {
    let by_id: BTreeMap<AttemptId, _> = record.attempts.iter().map(|a| (a.attempt_id, a)).collect();
    let mut acc: BTreeMap<String, RuleUsage> = BTreeMap::new();

    for pass in &record.passes {
        if pass.rule_ids.is_empty() || pass.attempt_ids.is_empty() {
            continue;
        }

        let mut rules = pass.rule_ids.clone();
        rules.sort();
        rules.dedup();
        let k = rules.len();

        for attempt_id in &pass.attempt_ids {
            let Some(a) = by_id.get(attempt_id) else {
                continue;
            };
            let in_tok = a.usage.input_tokens.unwrap_or(0);
            let out_tok = a.usage.output_tokens.unwrap_or(0);
            let reason_tok = a.usage.reasoning_tokens.unwrap_or(0);
            let ref_usd = a.reference.map_or(0, |r| r.0);

            for (idx, rule_id) in rules.iter().enumerate() {
                let entry = acc.entry(rule_id.clone()).or_insert_with(|| RuleUsage {
                    rule_id: rule_id.clone(),
                    attempts: 0,
                    input_tokens: 0,
                    output_tokens: 0,
                    reasoning_tokens: 0,
                    unknown_usage_attempts: 0,
                    cost: CostSummary::default(),
                });
                entry.attempts = entry.attempts.saturating_add(1);
                if a.charge_state != ChargeState::Released && !a.usage.complete() {
                    entry.unknown_usage_attempts = entry.unknown_usage_attempts.saturating_add(1);
                }

                entry.input_tokens = entry
                    .input_tokens
                    .saturating_add(split_share(in_tok, idx, k));
                entry.output_tokens = entry
                    .output_tokens
                    .saturating_add(split_share(out_tok, idx, k));
                entry.reasoning_tokens = entry
                    .reasoning_tokens
                    .saturating_add(split_share(reason_tok, idx, k));
                entry.cost.reference_estimate = MicroUsd(
                    entry
                        .cost
                        .reference_estimate
                        .0
                        .saturating_add(split_share(ref_usd, idx, k)),
                );
                match (a.charge_state, a.charge, a.billing) {
                    (ChargeState::Settled, Some(charge), _) => {
                        entry.cost.known = MicroUsd(
                            entry
                                .cost
                                .known
                                .0
                                .saturating_add(split_share(charge.0, idx, k)),
                        );
                    }
                    (ChargeState::Settled, None, BillingKind::SubscriptionQuota)
                    | (ChargeState::Released, ..) => {}
                    _ => {
                        entry.cost.unknown_cost_attempts =
                            entry.cost.unknown_cost_attempts.saturating_add(1);
                    }
                }
            }
        }
    }

    acc.into_values().collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use sych_core::config::Enforcement;
    use sych_core::model::{AttemptKind, AttemptRecord, ObservedUsage, RoutePlan};
    use sych_core::{AttemptId, FeeShare, SchemaVersion};

    use super::*;
    use crate::analysis::PlannedRoute;

    fn attempt(state: ChargeState, charge: Option<u64>, tokens: Option<u64>) -> AttemptRecord {
        AttemptRecord {
            attempt_id: AttemptId::new_v7(),
            kind: AttemptKind::Initial,
            template: "discovery@1".into(),
            schema_name: "discovery".into(),
            profile: "sub".into(),
            requested_model: "m".into(),
            resolved_model: None,
            upstream_provider: None,
            generation_id: None,
            billing: BillingKind::SubscriptionQuota,
            enforcement: Enforcement::SubscriptionObservable,
            reserved: MicroUsd(0),
            charge_state: state,
            charge: charge.map(MicroUsd),
            reference: tokens.map(|_| MicroUsd(7)),
            usage: ObservedUsage {
                input_tokens: tokens,
                output_tokens: tokens,
                reasoning_tokens: tokens.map(|t| t / 2),
            },
            billing_source: None,
            allowance: None,
            failure: None,
        }
    }

    #[test]
    fn quota_fee_and_unknowns_stay_apart() {
        let fee = FeeShare {
            period: "2026-10".into(),
            amount: MicroUsd(20_000_000),
            allocated: MicroUsd(10_000_000),
        };
        let record = AnalysisRecord {
            schema_version: SchemaVersion,
            plan: RoutePlan {
                chains: BTreeMap::new(),
                reviewer_panel: Vec::new(),
                revision: "test".into(),
            },
            routes: vec![
                PlannedRoute {
                    profile: "sub".into(),
                    model: "m".into(),
                    reasoning_effort: None,
                    upstreams: Vec::new(),
                    billing: BillingKind::SubscriptionQuota,
                    enforcement: Enforcement::SubscriptionObservable,
                    fixed_fee: Some(fee.clone()),
                },
                PlannedRoute {
                    profile: "unused".into(),
                    model: "m2".into(),
                    reasoning_effort: None,
                    upstreams: Vec::new(),
                    billing: BillingKind::ApiUsage,
                    enforcement: Enforcement::ApiHard,
                    fixed_fee: None,
                },
            ],
            passes: Vec::new(),
            assessments: Vec::new(),
            discovered: Vec::new(),
            answers: Vec::new(),
            candidates: Vec::new(),
            attempts: vec![
                attempt(ChargeState::Settled, None, Some(100)),
                attempt(ChargeState::Settled, Some(5), Some(10)),
                attempt(ChargeState::Unknown, None, None),
                attempt(ChargeState::Released, None, None),
            ],
            hops: Vec::new(),
        };
        let u = usage(&record);
        assert_eq!(
            (u.input_tokens, u.output_tokens, u.reasoning_tokens),
            (110, 110, 55)
        );
        assert_eq!(u.unknown_usage_attempts, 1, "released attempts never ran");
        assert_eq!(u.cost.known, MicroUsd(5), "the fee is not a per-run charge");
        assert_eq!(u.cost.reference_estimate, MicroUsd(14));
        assert_eq!(u.cost.unknown_cost_attempts, 1);
        assert_eq!(u.routes[0].quota_attempts, 1);
        assert_eq!(u.routes[0].fixed_fee, Some(fee));
        assert_eq!(
            u.routes.len(),
            1,
            "a planned route without attempts is not listed"
        );
    }
}
