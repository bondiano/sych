//! Pre-flight `#217` price-card and read-only tenant-spend budget checks.

use std::fmt::Write as _;

use sych_core::config::{BillingKind, Budget, Budgets, EffectiveConfig, Role};
use sych_core::depth::{BudgetExhaustedPolicy, DEEP_MIN_ATTEMPTS, ReviewDepthMode, RoutingBudget};
use sych_core::model::REQUEST_OUTPUT_TOKENS;
use sych_core::{MicroUsd, Timestamp};
use sych_storage::{Storage, StoreConfig, TENANT_LOCAL, TenantSpend};

use super::{ExecutionPlan, RoutedPlan, record_mode_skipped_checks};
use crate::backend::Routing;
use crate::review::Request;
use crate::storage;

/// Applies pre-flight `#217` price-card and tenant-pool budget checks once model routes are
/// resolved. Returns `true` if `deep_roles` changed from `true` to `false` (meaning the caller
/// must re-resolve `Routing` using base roles).
pub(in crate::review) fn apply_budget_preflight(
    args: &Request,
    effective: &EffectiveConfig,
    store: &StoreConfig,
    tenant_id: Option<&str>,
    model: Option<&Routing>,
    now: Timestamp,
    routed: &mut RoutedPlan,
) -> bool {
    let Some(routing) = routed.routing.as_mut() else {
        return false;
    };
    let settings = &effective.repository.config.review_depth;
    let tenant = tenant_id.unwrap_or(TENANT_LOCAL);
    let spend = read_tenant_spend(store, tenant, now);
    let remaining_money =
        remaining_money_budget(&routed.effective_budget, &effective.server.budgets, spend);

    let mut downgraded_from_deep = false;
    if routing.selected_mode == ReviewDepthMode::DeepVerification
        && settings.on_budget_exhausted == BudgetExhaustedPolicy::Downgrade
    {
        let deep_reason = deep_budget_insufficient_reason(
            &routed.effective_budget,
            settings.min_verification_budget_micro_usd,
            remaining_money,
            model,
        );
        if let Some(detail) = deep_reason {
            downgraded_from_deep = routed.passes.deep_roles;
            routing
                .requested_mode
                .get_or_insert(ReviewDepthMode::DeepVerification);
            routing.selected_mode = ReviewDepthMode::FastStatic;
            routing.budget_exhausted = true;
            let _ = write!(
                routing.reason,
                "; budget exhausted ({detail}); downgraded to fast_static"
            );
            routed.gaps.push(format!(
                "BUDGET_EXHAUSTED: {detail}; downgraded from deep_verification to fast_static"
            ));
            routed.passes.deep_roles = false;
            routed.passes.risk_audit = false;
            routed.passes.expansion_rounds = 0;
            routed.facts.semantic = false;
            routed.facts.architecture = false;
            routed.facts.error_contracts = false;
            routed.execution = if args.checks.is_empty() {
                ExecutionPlan::Skip
            } else {
                ExecutionPlan::Run(args.checks.clone())
            };

            if let Some(fast_budget) = settings.budgets.fast_static {
                let mut clamped = fast_budget;
                if let Some(global) = &settings.budget {
                    clamped = clamped.tighten(global);
                }

                if let Some(cli) = &args.budget_override {
                    clamped = clamped.tighten(cli);
                }

                routed.effective_budget =
                    clamped.tighten_server(&effective.server.budgets.analysis);
            }

            if let Some(rem) = remaining_money {
                routed.effective_budget.max_cost_micro_usd = Some(
                    routed
                        .effective_budget
                        .max_cost_micro_usd
                        .map_or(rem, |cap| MicroUsd(cap.0.min(rem.0))),
                );
            }

            routing.effective_budget = Some(RoutingBudget::from_budget(&routed.effective_budget));
            let profiles = args
                .execution
                .as_ref()
                .unwrap_or(&effective.server.execution);
            record_mode_skipped_checks(args, effective, profiles, routed);
            return downgraded_from_deep;
        }
    }

    check_single_call_budget(effective, store, tenant_id, model, now, routed);
    downgraded_from_deep
}

/// Checks whether the final resolved route (after any deep->fast_static downgrade) still fits at
/// least one fresh metered call inside remaining run/tenant budgets.
pub(in crate::review) fn check_single_call_budget(
    effective: &EffectiveConfig,
    store: &StoreConfig,
    tenant_id: Option<&str>,
    model: Option<&Routing>,
    now: Timestamp,
    routed: &mut RoutedPlan,
) {
    let Some(routing) = routed.routing.as_mut() else {
        return;
    };
    let tenant = tenant_id.unwrap_or(TENANT_LOCAL);
    let spend = read_tenant_spend(store, tenant, now);
    let remaining_money =
        remaining_money_budget(&routed.effective_budget, &effective.server.budgets, spend);
    if let Some(detail) = single_call_exhausted_reason(
        &routed.effective_budget,
        remaining_money,
        model,
        routing.selected_mode == ReviewDepthMode::FastStatic,
    ) {
        routing.budget_exhausted = true;
        if !routing.reason.contains(&detail) {
            let _ = write!(routing.reason, "; budget exhausted ({detail})");
        }

        let gap = format!("BUDGET_EXHAUSTED: {detail}");
        if !routed.gaps.contains(&gap) {
            routed.gaps.push(gap);
        }

        routing.push_skipped(
            "model_analysis",
            format!("{detail} (deterministic checks and cached checkpoints still run)"),
            true,
        );
        if let Some(rem) = remaining_money {
            routed.effective_budget.max_cost_micro_usd = Some(
                routed
                    .effective_budget
                    .max_cost_micro_usd
                    .map_or(rem, |cap| MicroUsd(cap.0.min(rem.0))),
            );
        }

        routing.effective_budget = Some(RoutingBudget::from_budget(&routed.effective_budget));
    }
}

fn read_tenant_spend(store: &StoreConfig, tenant_id: &str, now: Timestamp) -> TenantSpend {
    match storage::block_on(Storage::tenant_spend_if_exists(store, tenant_id, now)) {
        Ok(Ok(Some(spend))) => spend,
        Ok(Ok(None)) => TenantSpend::default(),
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "cannot read tenant spend for pre-flight budget check");
            TenantSpend::default()
        }
        Err(err) => {
            tracing::warn!(error = %err, "cannot start runtime for pre-flight budget check");
            TenantSpend::default()
        }
    }
}

fn remaining_money_budget(
    run_budget: &Budget,
    budgets: &Budgets,
    spend: TenantSpend,
) -> Option<MicroUsd> {
    let rem =
        |cap: Option<MicroUsd>, spent: MicroUsd| cap.map(|c| MicroUsd(c.0.saturating_sub(spent.0)));
    [
        run_budget.max_cost_micro_usd,
        rem(budgets.tenant_daily.max_cost_micro_usd, spend.day),
        rem(budgets.tenant_weekly.max_cost_micro_usd, spend.week),
        rem(budgets.tenant_monthly.max_cost_micro_usd, spend.month),
    ]
    .into_iter()
    .flatten()
    .min()
}

/// Minimum money reservation of one call on a role's primary metered route (reusing `#217` price
/// cards and `request_output_tokens`). Returns `None` if no metered primary route is present.
fn role_min_call_cost(model: &Routing, role: Role, budget: &Budget) -> Option<MicroUsd> {
    let per_request = u64::from(
        budget
            .max_output_tokens_per_request
            .unwrap_or(REQUEST_OUTPUT_TOKENS),
    );
    let primary = model.plan.chains.get(&role)?.first()?;
    let resolved = model.profiles.get(primary)?.as_ref().ok()?;
    if resolved.route.billing != BillingKind::ApiUsage {
        return None;
    }

    let price = resolved.price.as_ref()?;
    Some(price.cost(0, per_request))
}

/// Minimum money reservation of any metered route across the active roles when no subscription
/// route is available.
fn cheapest_metered_call_cost(
    model: &Routing,
    budget: &Budget,
    fast_static: bool,
) -> Option<MicroUsd> {
    let per_request = u64::from(
        budget
            .max_output_tokens_per_request
            .unwrap_or(REQUEST_OUTPUT_TOKENS),
    );
    let mut has_subscription = false;
    let mut min_cost: Option<MicroUsd> = None;
    for (role, chain) in &model.plan.chains {
        if fast_static && *role == Role::RiskAuditor {
            continue;
        }

        for name in chain {
            let Some(Ok(resolved)) = model.profiles.get(name) else {
                continue;
            };
            if resolved.route.billing == BillingKind::SubscriptionQuota {
                has_subscription = true;
                continue;
            }

            if let Some(price) = &resolved.price {
                let cost = price.cost(0, per_request);
                min_cost = Some(min_cost.map_or(cost, |m| MicroUsd(m.0.min(cost.0))));
            }
        }
    }
    if has_subscription { None } else { min_cost }
}

fn deep_budget_insufficient_reason(
    budget: &Budget,
    min_verification_floor: Option<MicroUsd>,
    remaining_money: Option<MicroUsd>,
    model: Option<&Routing>,
) -> Option<String> {
    if let Some(attempts) = budget.max_attempts
        && attempts < DEEP_MIN_ATTEMPTS
    {
        return Some(format!(
            "max_attempts {attempts} is below deep_verification minimum {DEEP_MIN_ATTEMPTS}"
        ));
    }

    if let (Some(floor), Some(rem)) = (min_verification_floor, remaining_money)
        && rem < floor
    {
        return Some(format!(
            "remaining budget {} micro-USD is below min_verification_budget_micro_usd {}",
            rem.0, floor.0
        ));
    }

    let (Some(rem), Some(model)) = (remaining_money, model) else {
        return None;
    };
    let reviewer_call = role_min_call_cost(model, Role::Reviewer, budget);
    let verifier_call = role_min_call_cost(model, Role::Verifier, budget);
    let auditor_call = role_min_call_cost(model, Role::RiskAuditor, budget);
    let required_min = match (reviewer_call, verifier_call, auditor_call) {
        (Some(r), Some(v), Some(a)) => Some(MicroUsd(r.0.saturating_add(v.0).saturating_add(a.0))),
        (Some(r), Some(v), None) => Some(MicroUsd(r.0.saturating_add(v.0))),
        (Some(r), None, Some(a)) => Some(MicroUsd(r.0.saturating_add(a.0))),
        (Some(r), None, None) => Some(MicroUsd(r.0.saturating_mul(u64::from(DEEP_MIN_ATTEMPTS)))),
        (None, Some(v), _) => Some(v),
        (None, None, Some(a)) => Some(a),
        (None, None, None) => None,
    };
    if let Some(need) = required_min
        && rem < need
    {
        return Some(format!(
            "remaining budget {} micro-USD cannot cover deep_verification minimum {} micro-USD",
            rem.0, need.0
        ));
    }

    None
}

fn single_call_exhausted_reason(
    budget: &Budget,
    remaining_money: Option<MicroUsd>,
    model: Option<&Routing>,
    fast_static: bool,
) -> Option<String> {
    if budget.max_attempts == Some(0) {
        return Some("max_attempts is 0".to_owned());
    }

    let (Some(rem), Some(model)) = (remaining_money, model) else {
        return None;
    };
    let min_call = cheapest_metered_call_cost(model, budget, fast_static)?;
    if rem < min_call {
        return Some(format!(
            "remaining budget {} micro-USD is below one call reservation ({} micro-USD)",
            rem.0, min_call.0
        ));
    }

    None
}
