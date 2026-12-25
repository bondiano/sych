//! Runtime review-depth routing: combines branch matching, change-risk escalation,
//! pre-flight verification availability, `#217` price-card budget checks against tenant pools,
//! and runtime fallback / mid-run budget accounting.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use sych_adapters::execution;
use sych_adapters::git::LocalSnapshot;
use sych_core::config::{Budget, CheckRequest, EffectiveConfig, Execution};
use sych_core::depth::{
    ChangeClass, DepthInput, ReviewDepthMode, ReviewRouting, RoutingBudget, detect_change_classes,
    resolve_depth,
};
use sych_core::model::TaskFailure;
use sych_core::{CiGap, SyntaxFacts};

use crate::analysis::{AnalysisRecord, PassStatus};
use crate::args::Switch;
use crate::review::Request;

mod budget;

pub(super) use budget::{apply_budget_preflight, check_single_call_budget};

/// Model analysis pass toggles selected by depth routing.
pub(super) struct AnalysisPasses {
    /// Whether `models.deep_roles` should be preferred when resolving routes.
    pub(super) deep_roles: bool,
    /// Whether independent high-risk audit passes run.
    pub(super) risk_audit: bool,
    /// Discovery expansion rounds allowed for this run.
    pub(super) expansion_rounds: u32,
}

/// Optional heavyweight fact-collection stages selected by depth routing.
pub(super) struct FactStages {
    /// Whether LSP semantic facts are collected (still gated by `--semantic on`).
    pub(super) semantic: bool,
    /// Whether SCIP architecture facts are collected (still gated by `--semantic on` and
    /// `architecture.enabled`; deterministic `check:` rules may still request SCIP separately).
    pub(super) architecture: bool,
    /// Whether error-handling contract extraction & pass are active.
    pub(super) error_contracts: bool,
    /// Whether bounded business-invariant extraction & pass are active.
    pub(super) invariants: Switch,
}

/// Whether server execution profiles run for this review (never during `--estimate`).
pub(super) enum ExecutionPlan {
    Skip,
    /// Run the listed checks; an empty vector means all server-allowed profiles.
    Run(Vec<CheckRequest>),
}

impl ExecutionPlan {
    pub(super) const fn is_run(&self) -> bool {
        matches!(self, Self::Run(_))
    }
}

/// Everything `review::execute` needs once review depth routing has been evaluated.
pub(super) struct RoutedPlan {
    /// Durable routing metadata stored on `ReviewResult` and `Estimate`; `None` when depth
    /// routing is inactive (legacy unrouted reviews).
    pub(super) routing: Option<ReviewRouting>,
    /// Effective analysis budget tightened inside `server.budgets.analysis`.
    pub(super) effective_budget: Budget,
    pub(super) passes: AnalysisPasses,
    pub(super) facts: FactStages,
    pub(super) execution: ExecutionPlan,
    /// Task gaps produced by verification fallback or pre-flight budget exhaustion.
    pub(super) gaps: Vec<String>,
}

impl RoutedPlan {
    /// Unrouted legacy behavior when `.sych/config.yaml` sets no `review_depth` and no explicit
    /// CLI depth/budget flags are given.
    fn unrouted(args: &Request, effective: &EffectiveConfig) -> Self {
        Self {
            routing: None,
            effective_budget: effective.server.budgets.analysis,
            passes: AnalysisPasses {
                deep_roles: args.deep,
                risk_audit: args.risk_audit,
                expansion_rounds: effective.repository.config.context.expansion_rounds,
            },
            facts: FactStages {
                semantic: args.semantic == Switch::On,
                architecture: args.semantic == Switch::On
                    && effective.repository.config.architecture.enabled,
                error_contracts: effective.repository.config.error_contracts.enabled,
                invariants: if effective.repository.config.invariants.enabled {
                    Switch::On
                } else {
                    Switch::Off
                },
            },
            execution: ExecutionPlan::Run(args.checks.clone()),
            gaps: Vec::new(),
        }
    }
}

/// Evaluates initial branch + risk + verification-availability routing before model resolution.
pub(super) fn plan_initial(
    args: &Request,
    snap: &LocalSnapshot,
    effective: &EffectiveConfig,
    syntax: &[SyntaxFacts],
    security_hits: bool,
) -> RoutedPlan {
    // Project reviews use `budgets.project` and whole-file discovery; change-based depth routing does not apply.
    if args.project.is_some() {
        return RoutedPlan::unrouted(args, effective);
    }

    let settings = &effective.repository.config.review_depth;
    let target_branch = snap.resolved_target_branch();
    let head_branch = snap.resolved_head_branch();
    let change_classes =
        detect_change_classes(&snap.manifest, syntax, &effective.repository, security_hits);
    let Some(mut plan) = resolve_depth(&DepthInput {
        settings,
        server_budget: &effective.server.budgets.analysis,
        target_ref: target_branch.as_deref(),
        head_ref: head_branch.as_deref(),
        manifest: &snap.manifest,
        change_classes: &change_classes,
        explicit_depth: args.depth,
        manual_deep: args.deep,
        budget_override: args.budget_override.as_ref(),
    }) else {
        return RoutedPlan::unrouted(args, effective);
    };

    let profiles = args
        .execution
        .as_ref()
        .unwrap_or(&effective.server.execution);
    let mut gaps = Vec::new();
    let mut execution_plan = ExecutionPlan::Skip;

    if plan.routing.selected_mode == ReviewDepthMode::DeepVerification {
        let desired = desired_verification_checks(args, profiles, &settings.verification_profiles);
        match check_verification_availability(args.comparison.fork, profiles, &desired) {
            Availability::Ready(runnable) => {
                execution_plan = ExecutionPlan::Run(runnable);
            }
            Availability::Partial { runnable, refused } => {
                execution_plan = ExecutionPlan::Run(runnable);
                plan.routing.verification_fallback = true;
                for (label, detail) in refused {
                    plan.routing
                        .push_skipped(format!("execution:{label}"), detail.clone(), true);
                    gaps.push(format!(
                        "VERIFICATION_UNAVAILABLE: execution:{label}: {detail}"
                    ));
                }
            }
            Availability::Unavailable { reason, skipped } => {
                let fallback = settings.on_verification_unavailable.fallback_mode();
                plan.routing.requested_mode = Some(ReviewDepthMode::DeepVerification);
                plan.routing.selected_mode = fallback;
                plan.routing.verification_fallback = true;
                let _ = write!(
                    plan.routing.reason,
                    "; verification unavailable ({reason}); fell back to {fallback}"
                );
                for (check, detail) in skipped {
                    plan.routing.push_skipped(check, detail, true);
                }
                gaps.push(format!(
                    "VERIFICATION_UNAVAILABLE: {reason}; fell back to {fallback}"
                ));
                if fallback == ReviewDepthMode::FastStatic
                    && let Some(fast_budget) = settings.budgets.fast_static
                {
                    let mut clamped = fast_budget;
                    if let Some(global) = &settings.budget {
                        clamped = clamped.tighten(global);
                    }

                    if let Some(cli) = &args.budget_override {
                        clamped = clamped.tighten(cli);
                    }

                    plan.effective_budget =
                        clamped.tighten_server(&effective.server.budgets.analysis);
                    plan.routing.effective_budget =
                        Some(RoutingBudget::from_budget(&plan.effective_budget));
                }
            }
        }
    } else if !args.checks.is_empty() {
        // Explicit `--check` CLI requests still run even on standard/fast_static runs.
        execution_plan = ExecutionPlan::Run(args.checks.clone());
    }

    let mut routed = build_mode_plan(
        args,
        effective,
        plan.routing,
        plan.effective_budget,
        execution_plan,
        gaps,
    );
    record_mode_skipped_checks(args, effective, profiles, &mut routed);
    routed
}

/// Applies runtime verification fallback when `deep_verification` attempted Docker execution
/// profiles and some or all failed/were refused.
pub(super) fn apply_execution_outcome(
    args: &Request,
    effective: &EffectiveConfig,
    executed_count: usize,
    exec_gaps: &[CiGap],
    routed: &mut RoutedPlan,
) {
    let Some(routing) = routed.routing.as_mut() else {
        return;
    };
    if exec_gaps.is_empty() || routing.selected_mode != ReviewDepthMode::DeepVerification {
        return;
    }

    for gap in exec_gaps {
        routing.push_skipped(
            gap.report.clone(),
            format!("{}: {}", gap.code, gap.detail),
            true,
        );
    }

    routing.verification_fallback = true;
    if executed_count == 0 {
        let fallback = effective
            .repository
            .config
            .review_depth
            .on_verification_unavailable
            .fallback_mode();
        routing
            .requested_mode
            .get_or_insert(ReviewDepthMode::DeepVerification);
        routing.selected_mode = fallback;
        let _ = write!(
            routing.reason,
            "; verification execution failed; fell back to {fallback}"
        );
        routed.gaps.push(format!(
            "VERIFICATION_UNAVAILABLE: execution profiles failed; fell back to {fallback}"
        ));
        if fallback == ReviewDepthMode::FastStatic {
            routed.passes.risk_audit = false;
            routed.passes.expansion_rounds = 0;
            routed.passes.deep_roles = false;
            routed.facts.semantic = false;
            routed.facts.architecture = false;
            routed.facts.error_contracts = false;
            routed.facts.invariants = Switch::Off;
            let profiles = args
                .execution
                .as_ref()
                .unwrap_or(&effective.server.execution);
            record_mode_skipped_checks(args, effective, profiles, routed);
        }
    }
}

/// Records any model passes denied mid-run by budget/deadline caps on `ReviewRouting`.
pub(super) fn record_analysis_budget_skips(routing: &mut ReviewRouting, record: &AnalysisRecord) {
    let mut saw_budget = false;
    for pass in &record.passes {
        if let PassStatus::Failed {
            failure: TaskFailure::Budget { denied },
        } = &pass.status
        {
            saw_budget = true;
            let label = if pass.rule_ids.is_empty() {
                format!("model:{}", pass.template)
            } else {
                format!("model:{}({})", pass.template, pass.rule_ids.join(","))
            };
            routing.push_skipped(label, format!("budget exhausted ({denied:?})"), true);
        }
    }
    if saw_budget {
        routing.budget_exhausted = true;
    }
}

fn build_mode_plan(
    args: &Request,
    effective: &EffectiveConfig,
    routing: ReviewRouting,
    effective_budget: Budget,
    execution: ExecutionPlan,
    gaps: Vec<String>,
) -> RoutedPlan {
    let mode = routing.selected_mode;
    let fast = mode == ReviewDepthMode::FastStatic;
    let semantic_on = args.semantic == Switch::On;
    RoutedPlan {
        passes: AnalysisPasses {
            deep_roles: match mode {
                ReviewDepthMode::DeepVerification => true,
                ReviewDepthMode::Standard => args.deep,
                ReviewDepthMode::FastStatic => false,
            },
            risk_audit: args.risk_audit && !fast,
            expansion_rounds: if fast {
                0
            } else {
                effective.repository.config.context.expansion_rounds
            },
        },
        facts: FactStages {
            semantic: semantic_on && !fast,
            architecture: semantic_on && !fast && effective.repository.config.architecture.enabled,
            error_contracts: effective.repository.config.error_contracts.enabled && !fast,
            invariants: if effective.repository.config.invariants.enabled && !fast {
                Switch::On
            } else {
                Switch::Off
            },
        },
        execution,
        effective_budget,
        routing: Some(routing),
        gaps,
    }
}

pub(super) fn record_mode_skipped_checks(
    args: &Request,
    effective: &EffectiveConfig,
    profiles: &Execution,
    routed: &mut RoutedPlan,
) {
    let Some(routing) = routed.routing.as_mut() else {
        return;
    };
    let mode = routing.selected_mode;
    let degraded = routing.budget_exhausted || routing.verification_fallback;
    let settings = &effective.repository.config.review_depth;

    if mode == ReviewDepthMode::FastStatic {
        let mode_note = if routing.budget_exhausted {
            "skipped after budget downgrade to fast_static"
        } else if routing.verification_fallback {
            "skipped after verification fallback to fast_static"
        } else {
            "skipped in fast_static mode"
        };

        if !routed.execution.is_run()
            && (profiles.enabled || !settings.verification_profiles.is_empty())
        {
            routing.push_skipped("execution_profiles", mode_note, degraded);
        }

        if args.risk_audit {
            routing.push_skipped("risk_audit", mode_note, degraded);
        }

        if effective.repository.config.context.expansion_rounds > 0 {
            routing.push_skipped("discovery_expansion", mode_note, degraded);
        }

        if !effective.server.models.deep_roles.is_empty() {
            routing.push_skipped("deep_roles", mode_note, degraded);
        }

        if args.semantic == Switch::On {
            routing.push_skipped("semantic_lsp", mode_note, degraded);
            if effective.repository.config.architecture.enabled {
                routing.push_skipped("architecture_scip", mode_note, degraded);
            }
        }

        if effective.repository.config.error_contracts.enabled
            && routing
                .matched_change_classes
                .contains(&ChangeClass::ErrorHandling)
        {
            routing.push_skipped("error_contracts", mode_note, degraded);
        }

        if effective.repository.config.invariants.enabled {
            routing.push_skipped("business_invariants", mode_note, degraded);
        }
    } else if mode == ReviewDepthMode::Standard
        && !routed.execution.is_run()
        && !routing.verification_fallback
        && (profiles.enabled || !settings.verification_profiles.is_empty())
    {
        routing.push_skipped("execution_profiles", "skipped in standard mode", false);
    }

    if args.semantic == Switch::Off && mode != ReviewDepthMode::FastStatic {
        routing.push_skipped(
            "semantic_lsp",
            "semantic analysis disabled (--semantic off)",
            mode == ReviewDepthMode::DeepVerification,
        );
    }
}

enum Availability {
    Ready(Vec<CheckRequest>),
    Partial {
        runnable: Vec<CheckRequest>,
        refused: Vec<(String, String)>,
    },
    Unavailable {
        reason: String,
        skipped: Vec<(String, String)>,
    },
}

fn desired_verification_checks(
    args: &Request,
    profiles: &Execution,
    configured: &[String],
) -> Vec<CheckRequest> {
    if !args.checks.is_empty() {
        return args.checks.clone();
    }

    if !configured.is_empty() {
        return configured
            .iter()
            .map(|p| CheckRequest {
                profile: p.clone(),
                params: BTreeMap::new(),
            })
            .collect();
    }

    execution::selected_checks(profiles, &[])
}

fn check_verification_availability(
    fork: bool,
    profiles: &Execution,
    desired: &[CheckRequest],
) -> Availability {
    if fork {
        let reason = "fork head cannot execute repository code".to_owned();
        let skipped = if desired.is_empty() {
            vec![("execution_profiles".to_owned(), reason.clone())]
        } else {
            desired
                .iter()
                .map(|c| (format!("execution:{}", c.label()), reason.clone()))
                .collect()
        };
        return Availability::Unavailable { reason, skipped };
    }

    if !profiles.enabled {
        let reason = "execution is disabled on this server".to_owned();
        let skipped = if desired.is_empty() {
            vec![("execution_profiles".to_owned(), reason.clone())]
        } else {
            desired
                .iter()
                .map(|c| (format!("execution:{}", c.label()), reason.clone()))
                .collect()
        };
        return Availability::Unavailable { reason, skipped };
    }

    if desired.is_empty() {
        let reason = "no allowed execution profiles configured on this server".to_owned();
        return Availability::Unavailable {
            skipped: vec![("execution_profiles".to_owned(), reason.clone())],
            reason,
        };
    }

    let mut runnable = Vec::new();
    let mut refused = Vec::new();
    for check in desired {
        match profiles.command(&check.profile, &check.params) {
            Ok(_) => runnable.push(check.clone()),
            Err(err) => refused.push((check.label(), err.to_string())),
        }
    }
    if runnable.is_empty() {
        let reason = refused
            .iter()
            .map(|(label, err)| format!("{label}: {err}"))
            .collect::<Vec<_>>()
            .join("; ");
        let skipped = refused
            .into_iter()
            .map(|(label, err)| (format!("execution:{label}"), err))
            .collect();
        return Availability::Unavailable { reason, skipped };
    }

    if !refused.is_empty() {
        return Availability::Partial { runnable, refused };
    }

    Availability::Ready(runnable)
}
