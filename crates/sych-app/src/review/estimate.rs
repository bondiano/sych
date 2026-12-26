//! `sych review --estimate`: what a review may cost, as an upper bound, before any model call.
//! The ledger enforces the same budget caps on the real run, so its reservations never add up to
//! more than this bound.

use std::collections::BTreeSet;
use std::fmt::Write;

use serde::Serialize;
use sych_core::config::{BillingKind, Budget, Role};
use sych_core::{MicroUsd, ProjectReviewMeta, ReviewDepthMode, ReviewPlan, ReviewRouting};

use crate::backend::Routing;
use crate::errors::Failure;
use crate::render::tag;

/// Whether an estimate bounds a change review (`budgets.analysis`) or a project review (`budgets.project`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstimateScope {
    Change,
    Project,
}

/// Output cap of one request when the budget sets none, as the gateway reserves it.
const DEFAULT_OUTPUT_PER_REQUEST: u64 = 2_000;

/// The upper bound of one review's model use: from its plan, routes and analysis budget, with
/// nothing called or stored.
#[derive(Debug, Serialize)]
pub struct Estimate {
    /// Always true: every number is a ceiling, not a forecast.
    pub upper_bound: bool,
    /// The review units, by title.
    pub units: Vec<String>,
    /// Files in scope whose content no model will see, and why.
    pub left_out: Vec<LeftOut>,
    pub calls: Vec<Calls>,
    pub max_attempts: Option<u32>,
    pub max_input_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
    /// The money ceiling; `None` when nothing bounds it.
    pub max_cost: Option<MicroUsd>,
    /// Attempts that may spend included subscription quota rather than money.
    pub quota_attempts: Option<u32>,
    pub routes: Vec<RouteBound>,
    /// Depth-routing decision (selected mode, rationale, skipped checks), when active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<ReviewRouting>,
    /// The budget whose caps bound it, e.g. `analysis` for `budgets.analysis`.
    pub budget: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct LeftOut {
    pub path: String,
    pub reason: String,
}

/// Model calls one pass may make: at most `up_to`, or only within the attempt cap.
#[derive(Debug, Serialize)]
pub struct Calls {
    pub pass: &'static str,
    pub up_to: Option<usize>,
}

/// A profile the run may route to and how it bills.
#[derive(Debug, Serialize)]
pub struct RouteBound {
    pub profile: String,
    pub model: String,
    pub billing: BillingKind,
    pub input_per_mtok: Option<u64>,
    pub output_per_mtok: Option<u64>,
}

/// What a review does once it is planned, before the first model call.
#[derive(Debug, Clone, Copy)]
pub enum Gate {
    /// Runs: a server job, an eval case, `--yes`, or no terminal to ask on.
    Run,
    /// `--estimate`: stops and returns the upper bound.
    Estimate,
    /// Asks `ask` first when the money ceiling is over `above`.
    Confirm {
        above: MicroUsd,
        ask: fn(&Estimate) -> bool,
    },
}

/// Applies `gate` to a planned review: `Some` is the estimate to return in its place; a
/// declined one stops before any model call.
#[allow(clippy::too_many_arguments)]
pub(super) fn check(
    gate: Gate,
    plan: &ReviewPlan,
    routing: Option<&Routing>,
    budget: &Budget,
    depth: Option<&ReviewRouting>,
    scope: EstimateScope,
    project_meta: Option<&ProjectReviewMeta>,
    has_requirements: bool,
) -> Result<Option<Estimate>, Failure> {
    let build = || {
        let mut estimate = of(plan, routing, budget, depth, scope, project_meta);
        if has_requirements && routing.is_some() {
            estimate.calls.push(Calls {
                pass: "task requirements",
                up_to: Some(2),
            });
        }

        estimate
    };
    match gate {
        Gate::Run => Ok(None),
        Gate::Estimate => Ok(Some(build())),
        Gate::Confirm { above, ask } => {
            let estimate = build();
            if estimate.above(above) && !ask(&estimate) {
                return Err(Failure::Cancelled(
                    "not confirmed; no model was called and no run was stored".into(),
                ));
            }

            Ok(None)
        }
    }
}

impl Estimate {
    /// Whether the money ceiling is over `limit`; no ceiling is over any limit.
    pub fn above(&self, limit: MicroUsd) -> bool {
        self.max_cost.is_none_or(|cost| cost > limit)
    }
}

/// The estimate of a review with this plan, over `routing` (none: no model, no cost) within
/// the analysis or project `budget`.
pub fn of(
    plan: &ReviewPlan,
    routing: Option<&Routing>,
    budget: &Budget,
    depth: Option<&ReviewRouting>,
    scope: EstimateScope,
    project_meta: Option<&ProjectReviewMeta>,
) -> Estimate {
    let budget_name = match scope {
        EstimateScope::Change => "analysis",
        EstimateScope::Project => "project",
    };
    let units = match project_meta {
        Some(meta) if !meta.selected.is_empty() => meta
            .selected
            .iter()
            .map(|s| format!("{} — {}", s.path, s.reason))
            .collect(),
        _ => plan.scope.units.iter().map(|u| u.title.clone()).collect(),
    };
    let left_out = plan
        .unreviewed
        .iter()
        .chain(&plan.scope.excluded)
        .map(|g| LeftOut {
            path: g.path.to_string(),
            reason: g.reason.clone(),
        })
        .collect();
    let mut estimate = Estimate {
        upper_bound: true,
        units,
        left_out,
        calls: Vec::new(),
        max_attempts: Some(0),
        max_input_tokens: Some(0),
        max_output_tokens: Some(0),
        max_cost: Some(MicroUsd(0)),
        quota_attempts: None,
        routes: Vec::new(),
        routing: depth.cloned(),
        budget: budget_name,
    };
    let Some(routing) = routing else {
        return estimate;
    };

    let fast_static = depth.is_some_and(|d| d.selected_mode == ReviewDepthMode::FastStatic);
    let skip_role = (fast_static || scope == EstimateScope::Project).then_some(Role::RiskAuditor);
    let panel_slots = routing.plan.reviewer_panel.len().max(1);
    estimate.routes = routes(routing, skip_role);
    estimate.calls = match scope {
        EstimateScope::Change => vec![
            Calls {
                pass: "discovery",
                up_to: Some(plan.scope.units.len() * panel_slots),
            },
            Calls {
                pass: "rule review",
                up_to: Some(plan.obligations.len()),
            },
            Calls {
                pass: if fast_static {
                    "verification and repair"
                } else {
                    "verification, expansion and repair"
                },
                up_to: None,
            },
        ],
        EstimateScope::Project => vec![
            Calls {
                pass: "discovery",
                up_to: Some(plan.scope.units.len() * panel_slots),
            },
            Calls {
                pass: "verification and repair",
                up_to: None,
            },
            Calls {
                pass: "synthesis",
                up_to: Some(usize::from(!plan.scope.units.is_empty())),
            },
        ],
    };

    bound(&mut estimate, budget);
    estimate
}

fn routes(routing: &Routing, skip_role: Option<Role>) -> Vec<RouteBound> {
    let mut names: BTreeSet<&String> = routing
        .plan
        .chains
        .iter()
        .filter(|(role, _)| Some(**role) != skip_role)
        .flat_map(|(_, chain)| chain)
        .collect();
    if skip_role != Some(Role::Reviewer) {
        names.extend(routing.plan.reviewer_panel.iter().flatten());
    }

    names
        .into_iter()
        .filter_map(|name| routing.profiles.get(name)?.as_ref().ok())
        .map(|r| RouteBound {
            profile: r.route.profile.clone(),
            model: r.route.model.clone(),
            billing: r.route.billing,
            input_per_mtok: r.price.as_ref().map(|p| p.input_per_mtok),
            output_per_mtok: r.price.as_ref().map(|p| p.output_per_mtok),
        })
        .collect()
}

/// The estimate of one structured call of a command, `pass`, and its repairs over `routing`
/// within `budgets.<name>` (`budget`); `units` are what it reads, `left_out` what it does not.
pub fn one_call(
    routing: &Routing,
    (name, budget): (&'static str, &Budget),
    pass: &'static str,
    units: Vec<String>,
    left_out: Vec<LeftOut>,
) -> Estimate {
    let mut estimate = Estimate {
        upper_bound: true,
        units,
        left_out,
        calls: vec![
            Calls {
                pass,
                up_to: Some(1),
            },
            Calls {
                pass: "repair",
                up_to: None,
            },
        ],
        max_attempts: None,
        max_input_tokens: None,
        max_output_tokens: None,
        max_cost: None,
        quota_attempts: None,
        routes: routes(routing, None),
        routing: None,
        budget: name,
    };
    bound(&mut estimate, budget);
    estimate
}

/// Fills the ceilings of `estimate` over its routes from its run `budget`: the caps the
/// ledger enforces, and the dearest metered route answering every token they allow.
fn bound(estimate: &mut Estimate, budget: &Budget) {
    let attempts = budget.max_attempts;
    let input = budget.max_input_tokens.map(u64::from);
    let per_request = budget
        .max_output_tokens_per_request
        .map_or(DEFAULT_OUTPUT_PER_REQUEST, u64::from);
    let output = match (budget.max_output_tokens, attempts) {
        (Some(cap), Some(n)) => Some(u64::from(cap).min(u64::from(n) * per_request)),
        (Some(cap), None) => Some(u64::from(cap)),
        (None, Some(n)) => Some(u64::from(n) * per_request),
        (None, None) => None,
    };
    estimate.max_attempts = attempts;
    estimate.max_input_tokens = input;
    estimate.max_output_tokens = output;

    let metered: Vec<&RouteBound> = estimate
        .routes
        .iter()
        .filter(|r| r.billing == BillingKind::ApiUsage)
        .collect();
    if metered.len() < estimate.routes.len() {
        estimate.quota_attempts = attempts;
    }

    if metered.is_empty() {
        estimate.max_cost = Some(MicroUsd(0));
        return;
    }

    let priced = input.zip(output).and_then(|(input, output)| {
        let mtok = |tokens: u64, per: Option<u64>| {
            per.map(|per| (u128::from(tokens) * u128::from(per)).div_ceil(1_000_000))
        };
        metered
            .iter()
            .map(|r| Some(mtok(input, r.input_per_mtok)? + mtok(output, r.output_per_mtok)?))
            .try_fold(0u128, |max, cost| Some(max.max(cost?)))
            .map(|cost| MicroUsd(u64::try_from(cost).unwrap_or(u64::MAX)))
    });
    estimate.max_cost = match (budget.max_cost_micro_usd, priced) {
        (Some(cap), Some(priced)) => Some(cap.min(priced)),
        (cap, priced) => cap.or(priced),
    };
}

fn usd(m: MicroUsd) -> String {
    format!("${}.{:06}", m.0 / 1_000_000, m.0 % 1_000_000)
}

/// The estimate as the terminal shows it.
pub fn text(e: &Estimate) -> String {
    let mut out = String::from(
        "Estimate: an upper bound, not a forecast; no model was called and no run was stored.\n",
    );
    if let Some(r) = &e.routing {
        match r.requested_mode {
            Some(req) if req != r.selected_mode => {
                let _ = writeln!(out, "Mode: {} (requested {req})", r.selected_mode);
            }
            _ => {
                let _ = writeln!(out, "Mode: {}", r.selected_mode);
            }
        }
        let _ = writeln!(out, "Reason: {}", r.reason);
        if !r.skipped_checks.is_empty() {
            let _ = writeln!(out, "Skipped checks: {}", r.skipped_checks.len());
            for skip in &r.skipped_checks {
                let _ = writeln!(out, "- {}: {}", skip.check, skip.reason);
            }
        }
    }

    let _ = writeln!(out, "Units: {}", e.units.len());
    for unit in &e.units {
        let _ = writeln!(out, "- {unit}");
    }

    if !e.left_out.is_empty() {
        let _ = writeln!(out, "Left out of the models: {}", e.left_out.len());
        for gap in &e.left_out {
            let _ = writeln!(out, "- {}: {}", gap.path, gap.reason);
        }
    }

    if e.routes.is_empty() {
        out.push_str("Model calls: none (no model route).\n");
        return out;
    }

    out.push_str("Model calls:\n");
    for calls in e.calls.iter().filter(|c| c.up_to != Some(0)) {
        match calls.up_to {
            Some(n) => {
                let _ = writeln!(out, "- {}: up to {n}", calls.pass);
            }
            None => {
                let _ = writeln!(out, "- {}: within the attempt cap", calls.pass);
            }
        }
    }

    let cap = |v: Option<String>| v.unwrap_or_else(|| "no cap".into());
    let _ = writeln!(
        out,
        "At most: {} attempts, {} input and {} output tokens, {}",
        cap(e.max_attempts.map(|n| n.to_string())),
        cap(e.max_input_tokens.map(|n| n.to_string())),
        cap(e.max_output_tokens.map(|n| n.to_string())),
        e.max_cost.map_or_else(
            || "no money cap".into(),
            |m| format!("{} (budgets.{} and price cards)", usd(m), e.budget)
        )
    );
    if let Some(n) = e.quota_attempts {
        let _ = writeln!(
            out,
            "Subscription routes spend included quota, up to {n} attempts, not money per call."
        );
    }

    for r in &e.routes {
        let price = match (r.input_per_mtok, r.output_per_mtok) {
            (Some(i), Some(o)) => format!(
                "{} in / {} out per 1M tokens",
                usd(MicroUsd(i)),
                usd(MicroUsd(o))
            ),
            _ => "no price card".into(),
        };
        let _ = writeln!(
            out,
            "- route {}: {}, {}, {price}",
            r.profile,
            r.model,
            tag(&r.billing)
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(billing: BillingKind, price: Option<(u64, u64)>) -> RouteBound {
        RouteBound {
            profile: "p".into(),
            model: "m".into(),
            billing,
            input_per_mtok: price.map(|p| p.0),
            output_per_mtok: price.map(|p| p.1),
        }
    }

    fn bounded(routes: Vec<RouteBound>, budget: &Budget) -> Estimate {
        let mut e = Estimate {
            upper_bound: true,
            units: Vec::new(),
            left_out: Vec::new(),
            calls: Vec::new(),
            max_attempts: None,
            max_input_tokens: None,
            max_output_tokens: None,
            max_cost: None,
            quota_attempts: None,
            routes,
            routing: None,
            budget: "analysis",
        };
        bound(&mut e, budget);
        e
    }

    #[test]
    fn money_is_the_lower_of_the_budget_cap_and_the_dearest_price_card() {
        let budget = Budget {
            max_cost_micro_usd: Some(MicroUsd(600_000)),
            max_attempts: Some(12),
            max_input_tokens: Some(512_000),
            max_output_tokens: Some(24_000),
            ..Budget::default()
        };
        let cheap = route(BillingKind::ApiUsage, Some((300_000, 1_200_000)));
        let e = bounded(vec![cheap], &budget);
        // 512k × $0.30/M + 24k × $1.20/M.
        assert_eq!(e.max_cost, Some(MicroUsd(182_400)));
        assert_eq!(
            (e.max_output_tokens, e.quota_attempts),
            (Some(24_000), None)
        );
        let dear = route(BillingKind::ApiUsage, Some((5_000_000, 20_000_000)));
        assert_eq!(
            bounded(vec![dear], &budget).max_cost,
            Some(MicroUsd(600_000))
        );
        // No price card and no money cap: nothing bounds the money.
        let unpriced = route(BillingKind::ApiUsage, None);
        let uncapped = Budget {
            max_cost_micro_usd: None,
            ..budget
        };
        let e = bounded(vec![unpriced], &uncapped);
        assert!(e.max_cost.is_none() && e.above(MicroUsd(u64::MAX)));
    }

    #[test]
    fn a_subscription_route_spends_quota_not_money() {
        let budget = Budget {
            max_attempts: Some(12),
            ..Budget::default()
        };
        let e = bounded(vec![route(BillingKind::SubscriptionQuota, None)], &budget);
        assert_eq!(e.max_cost, Some(MicroUsd(0)));
        assert_eq!(e.quota_attempts, Some(12));
        assert_eq!(e.max_output_tokens, Some(12 * DEFAULT_OUTPUT_PER_REQUEST));
        assert!(!e.above(MicroUsd(0)));
    }
}
