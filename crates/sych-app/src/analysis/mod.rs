//! Model passes of one review: required assessments first, so discovery can
//! never spend the verification reserve, though they and the audit leave discovery a share
//! of the attempts; then the independent high-risk audit, discovery
//! with typed context asks, and verification of every candidate. A discovery batch that
//! shows an obligation whole assesses it in the same call (`review@1`), which comes first.
//! Each pass goes through the gateway and ledger; a failed or denied pass leaves an
//! explicit gap.

use std::cmp::Reverse;

use serde::Serialize;
use sych_adapters::git::LocalSnapshot;
use sych_core::analysis::{
    self, AssessmentRecord, Discovered, PriorRevisionContext, merge_overlapping, prompts,
};
use sych_core::broker::{EvidencePacket, OpStatus};
use sych_core::config::{AggregationMode, BillingKind, Enforcement, ReasoningEffort, Role};
use sych_core::model::{
    AttemptRecord, HopRecord, Ledger, ModelProvider, RoutePlan, Router, TaskFailure,
};
use sych_core::{
    Assessment, Candidate, CodeRef, Evidence, FeeShare, Finding, NOT_ASSESSED, ObligationId,
    ObligationStatus, PlannedObligation, ReviewPlan, RiskLevel, RunFacts, SchemaVersion,
};

mod error_contract;
mod expand;
mod parts;
mod passes;
mod redo;
mod replay;
mod verify;

use parts::{Assessing, BatchRules, Combined, Task};
use redo::{cut_short, refused};

/// Answers kept per context ask; each is a span the verifier sees.
const MAX_REFS_PER_ANSWER: usize = 3;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PassStatus {
    Done,
    Failed {
        failure: TaskFailure,
    },
    Skipped {
        reason: String,
    },
    /// Cut short and done again over smaller batches; its calls are still accounted.
    Split {
        failure: TaskFailure,
    },
}

/// One planned model call and what happened to it; no prompt text.
#[derive(Debug, Clone, Serialize)]
pub struct Pass {
    pub template: String,
    /// Packets shown in the call; a discovery batch shows several.
    pub packets: Vec<usize>,
    pub obligation_id: Option<ObligationId>,
    /// Prompt-evaluated rule IDs (`Rule::id`) this pass spent model calls on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_ids: Vec<String>,
    pub status: PassStatus,
    pub attempt_ids: Vec<sych_core::AttemptId>,
    /// The parent run whose checkpoint answered; no call was made.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reused_from: Option<sych_core::RunId>,
    /// What the reused answer's call cost when it was made, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved: Option<sych_core::MicroUsd>,
    /// Why the accepted answer was not checkpointed; a successor asks again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AskAnswer {
    pub packet: usize,
    pub question: String,
    pub operation: analysis::AskOperation,
    pub status: Option<OpStatus>,
    pub refs: usize,
    pub limitations: Vec<String>,
}

/// One profile the run's plan may dispatch to.
#[derive(Debug, Clone, Serialize)]
pub struct PlannedRoute {
    pub profile: String,
    pub model: String,
    /// Profile settings sent with each request; the app fills them from the resolved profile.
    pub reasoning_effort: Option<ReasoningEffort>,
    pub upstreams: Vec<String>,
    pub billing: BillingKind,
    pub enforcement: Enforcement,
    /// The subscription fee of the month the run fell in; API routes have none.
    pub fixed_fee: Option<FeeShare>,
}

/// The `analysis` artifact: routes, passes, accepted and refused model output, attempts.
#[derive(Debug, Clone, Serialize)]
pub struct AnalysisRecord {
    pub schema_version: SchemaVersion,
    /// Chains per role and their revision, fixed for the run.
    pub plan: RoutePlan,
    /// The resolved profiles of the plan, primary of the reviewer first.
    pub routes: Vec<PlannedRoute>,
    pub passes: Vec<Pass>,
    pub assessments: Vec<AssessmentRecord>,
    pub discovered: Vec<Discovered>,
    pub answers: Vec<AskAnswer>,
    pub candidates: Vec<Candidate>,
    pub attempts: Vec<AttemptRecord>,
    /// Every profile each task visited, with why it moved on or stopped.
    pub hops: Vec<HopRecord>,
}

pub struct Outcome {
    pub assessments: Vec<Assessment>,
    pub candidates: Vec<Candidate>,
    pub findings: Vec<Finding>,
    pub record: AnalysisRecord,
    /// A budget, deadline, attempt or output limit stopped some pass.
    pub limit_reached: bool,
    /// Failed passes and dropped model output, for the result's unresolved questions.
    pub gaps: Vec<String>,
    /// Open model questions: reported, but they do not lower coverage.
    pub questions: Vec<String>,
}

/// Whether discovery runs on every review unit or only on batches carrying prompt rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveryScope {
    AllUnits,
    PromptRulesOnly,
}

/// Whether the model passes are reviewing a change diff or existing project code.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReviewScope {
    #[default]
    Change,
    Project,
}

pub struct Engine<'a, P, L> {
    pub router: Router<'a, P, L>,
    pub snap: &'a LocalSnapshot,
    pub plan: &'a ReviewPlan,
    pub packets: &'a [EvidencePacket],
    /// Source evidence of each packet, aligned with `packets`.
    pub packet_evidence: &'a [Evidence],
    pub facts: &'a RunFacts,
    pub evidence: &'a [Evidence],
    /// Locations existing diagnostics already report.
    pub known: Vec<CodeRef>,
    /// Shown tokens one discovery request may batch (`context.max_tokens_per_request`, or
    /// less for the reviewer's profile).
    pub batch_tokens: u32,
    /// Review units one discovery request may batch (the reviewer profile's
    /// `max_units_per_call`); `usize::MAX` without a bound.
    pub batch_units: usize,
    /// The independent high-risk search; off only for an evaluation baseline.
    pub risk_audit: bool,
    /// Verification of candidates; off only for evaluation baseline A (one reviewer).
    pub verify: bool,
    /// Whether general defect discovery runs on batches that carry no prompt rules.
    pub discovery_scope: DiscoveryScope,
    /// Diff-based change review vs whole-file existing-code project review.
    pub review_scope: ReviewScope,
    /// Further discovery rounds a batch may earn with answered asks (`context.expansion_rounds`).
    pub expansion_rounds: u32,
    /// Multi-reviewer aggregation mode (`Evidence` default, or `VoteThenEvidence`).
    pub aggregation_mode: AggregationMode,
    /// Distinct reviewer votes required when `aggregation_mode` is `VoteThenEvidence`.
    pub min_votes: Option<u32>,
    /// Override of `discovery_expansion` rounds when a reviewer panel has >1 slot (`0` default).
    pub panel_expansion_rounds: u32,
    /// The author's description of the change, for the discovery, review and expansion prompts
    /// ([`analysis::intent::with_intent`]); no verifier and no risk audit sees it.
    pub intent: Option<&'a str>,
    /// Model calls in flight at once (`budgets.analysis.max_parallel_calls`), at least 1.
    pub parallel: usize,
    /// `review.language`: every prompt asks for prose in it.
    pub language: sych_core::ReviewLanguage,
    /// `review.fixture_paths`: a candidate anchored only there is dropped.
    pub fixture_paths: &'a [String],
    /// The `security` profile: discovery also hunts security defects.
    pub security: bool,
    /// Earlier completed findings and dismissed rationales of this change (server runs).
    pub prior_revision: &'a PriorRevisionContext,
}

fn needs_assessment(planned: &PlannedObligation) -> bool {
    planned.check.is_none()
        && matches!(&planned.obligation.status,
            ObligationStatus::Unknown { reason_code, .. } if reason_code == NOT_ASSESSED)
}

impl<P: ModelProvider, L: Ledger> Engine<'_, P, L> {
    pub(super) fn panel_slots(&self) -> usize {
        self.router.plan.reviewer_panel.len().max(1)
    }

    pub(super) fn panel_active(&self) -> bool {
        self.router.plan.reviewer_panel.len() > 1
    }

    /// Resolved profiles of the plan in chain order, the reviewer's primary first.
    fn routes(&self) -> Vec<PlannedRoute> {
        let r = &self.router;
        let period = (r.now)().strftime("%Y-%m").to_string();
        let mut names: Vec<&String> = Vec::new();
        for name in r
            .plan
            .chains
            .values()
            .flatten()
            .chain(r.plan.reviewer_panel.iter().flatten())
        {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        if let Some(primary) = r.plan.chains.get(&Role::Reviewer).and_then(|c| c.first()) {
            names.retain(|n| *n != primary);
            names.insert(0, primary);
        }

        names
            .into_iter()
            .filter_map(|name| r.hops.get(name)?.as_ref().ok())
            .map(|hop| PlannedRoute {
                profile: hop.route.profile.clone(),
                model: hop.route.model.clone(),
                reasoning_effort: None,
                upstreams: Vec::new(),
                billing: hop.route.billing,
                enforcement: hop.route.enforcement,
                fixed_fee: hop
                    .fixed_fee
                    .filter(|_| hop.route.billing == BillingKind::SubscriptionQuota)
                    .map(|fee| FeeShare {
                        period: period.clone(),
                        amount: fee.amount_micro_usd,
                        allocated: fee.allocated_micro_usd,
                    }),
            })
            .collect()
    }

    fn planned_obligations(&self) -> Vec<&PlannedObligation> {
        let mut planned: Vec<&PlannedObligation> = self
            .plan
            .obligations
            .iter()
            .filter(|o| needs_assessment(o))
            .collect();
        planned.sort_by_key(|o| (!o.obligation.required, Reverse(o.obligation.risk_level)));
        planned
    }

    pub async fn run(&self) -> Outcome {
        let mut out = self.part();
        out.record.routes = self.routes();
        let planned = self.planned_obligations();

        // Obligations a discovery batch shows whole are assessed in that batch's one call.
        let batches = self.discovery_batches();
        let reviews = self.reviews(&batches, &planned);
        // The passes before discovery leave it a share of the attempts; with a share they also
        // leave the verifier its attempt, which discovery itself cannot spend.
        let share = self
            .router
            .limits
            .discovery_share((batches.len() - reviews.len()) * self.panel_slots());
        let (assessing_keeps, audit_keeps) = (share + u32::from(share > 0), share + 1);
        // Combined and standalone calls share one queue in the obligations' order, so a tight
        // budget is spent on the required and riskier ones first.
        let assessing = self.stage_one_tasks(&planned, reviews, assessing_keeps);
        let mut reviewed = Vec::new();
        let mut unreviewed = Vec::new();
        let mut error_contract_verify = Vec::new();
        for (part, outcome) in self.each(assessing).await {
            match outcome {
                // Turned away by the provider, its units are searched like a cut one's.
                Assessing::Review(_, obligations) if cut_short(&part) || refused(&part) => {
                    out.absorb_cut(part);
                    unreviewed.extend(obligations);
                }
                Assessing::Review(review, _) => {
                    out.absorb(part);
                    reviewed.push(*review);
                }
                Assessing::ErrorContract(chunks) => {
                    out.absorb(part);
                    error_contract_verify.extend(chunks);
                }
                Assessing::Standalone => out.absorb(part),
            }
        }
        // Its units go to discovery below, which splits them further.
        self.assess_alone(unreviewed, assessing_keeps, &mut out)
            .await;

        let searching = self.stage_two_tasks(
            &planned,
            &batches,
            reviewed,
            error_contract_verify,
            audit_keeps,
        );
        self.searches(searching, &mut out).await;
        out.findings = merge_overlapping(out.findings);
        out.record.candidates.clone_from(&out.candidates);
        out
    }

    fn stage_one_tasks<'s>(
        &'s self,
        planned: &[&'s PlannedObligation],
        reviews: Vec<Combined<'s>>,
        assessing_keeps: u32,
    ) -> Vec<Task<'s, Assessing<'s>>> {
        let rank = |id: ObligationId| planned.iter().position(|p| p.obligation.id == id);
        let mut assessing: Vec<(usize, Task<'s, Assessing<'s>>)> = Vec::new();
        let mut assessed_in_review = Vec::new();
        for (batch, context, rules, assessed) in reviews {
            assessed_in_review.extend(assessed.iter().map(|&i| rules.obligations[i].obligation.id));
            let first = assessed
                .iter()
                .filter_map(|&i| rank(rules.obligations[i].obligation.id))
                .min()
                .unwrap_or(usize::MAX);
            let obligations: Vec<&PlannedObligation> =
                assessed.iter().map(|&i| rules.obligations[i]).collect();
            assessing.push((
                first,
                Box::pin(async move {
                    let mut part = self.part();
                    let (context, found) = self
                        .review(
                            batch,
                            &rules,
                            &assessed,
                            context,
                            assessing_keeps,
                            &mut part,
                        )
                        .await;
                    (
                        part,
                        Assessing::Review(Box::new((batch, rules, context, found)), obligations),
                    )
                }),
            ));
        }
        for (i, &obligation) in planned
            .iter()
            .enumerate()
            .filter(|(_, o)| !assessed_in_review.contains(&o.obligation.id))
        {
            assessing.push((
                i,
                Box::pin(async move {
                    let mut part = self.part();
                    if obligation.about_error_contract {
                        let chunks = self
                            .assess_error_contract(obligation, assessing_keeps, &mut part)
                            .await;
                        (part, Assessing::ErrorContract(chunks))
                    } else {
                        self.assess(obligation, assessing_keeps, &mut part).await;
                        (part, Assessing::Standalone)
                    }
                }),
            ));
        }
        assessing.sort_by_key(|(rank, _)| *rank);
        assessing.into_iter().map(|(_, task)| task).collect()
    }

    fn stage_two_tasks<'s>(
        &'s self,
        planned: &'s [&'s PlannedObligation],
        batches: &'s [Vec<usize>],
        reviewed: Vec<parts::Reviewed<'s>>,
        error_contract_verify: Vec<parts::ErrorContractChunk<'s>>,
        audit_keeps: u32,
    ) -> Vec<Task<'s, Option<&'s Vec<usize>>>> {
        let done: Vec<&Vec<usize>> = reviewed.iter().map(|(batch, ..)| *batch).collect();
        let mut searching = self.audits(planned, audit_keeps);
        for (index, rules, mut context, found) in error_contract_verify {
            searching.push(Box::pin(async move {
                let mut part = self.part();
                if !found.asks.is_empty() {
                    self.answer(index, &found.asks, &mut context, &mut part);
                }

                self.verify(&[index], &rules, context, Some(found), &mut part)
                    .await;
                (part, None)
            }));
        }
        for (batch, rules, context, found) in reviewed {
            searching.push(Box::pin(async move {
                let mut part = self.part();
                self.expand_and_verify(batch, &rules, context, found, &mut part)
                    .await;
                (part, None)
            }));
        }
        for batch in batches.iter().filter(|b| !done.contains(b)) {
            if self.should_search(batch) {
                searching.push(Box::pin(
                    async move { (self.search(batch).await, Some(batch)) },
                ));
            }
        }
        searching
    }

    fn should_search(&self, batch: &[usize]) -> bool {
        batch
            .iter()
            .any(|&i| self.packet_searchable(&self.packets[i]))
    }

    /// The batches that show some of `planned` whole and assess them in their one call.
    /// Disabled when a multi-reviewer panel is active so obligation assessments stay single-pass
    /// while defect discovery fans out across every panel slot.
    fn reviews<'s>(
        &'s self,
        batches: &'s [Vec<usize>],
        planned: &[&PlannedObligation],
    ) -> Vec<Combined<'s>> {
        if self.panel_active() {
            return Vec::new();
        }

        batches
            .iter()
            .filter_map(|batch| {
                let (context, rules) = self.batch_view(batch);
                let assessed: Vec<usize> = (0..rules.obligations.len())
                    .filter(|&i| {
                        !rules.obligations[i].about_error_contract
                            && planned
                                .iter()
                                .any(|p| p.obligation.id == rules.obligations[i].obligation.id)
                            && self.shown_whole(rules.obligations[i].obligation.id, batch)
                    })
                    .collect();
                (!assessed.is_empty()).then_some((batch, context, rules, assessed))
            })
            .collect()
    }

    /// The independent searches of the high-risk obligations, one per verification chunk;
    /// each leaves `kept` attempts to discovery and the verifier.
    fn audits<'s>(
        &'s self,
        planned: &[&'s PlannedObligation],
        kept: u32,
    ) -> Vec<Task<'s, Option<&'s Vec<usize>>>> {
        planned
            .iter()
            .filter(|o| {
                self.risk_audit
                    && !o.about_error_contract
                    && o.obligation.risk_level >= RiskLevel::High
            })
            .flat_map(|&o| {
                self.verification_packets(o.obligation.id)
                    .map(move |i| -> Task<'s, _> {
                        Box::pin(async move { (self.audit(o, i, kept).await, None) })
                    })
            })
            .collect()
    }

    /// The independent search for one high-risk obligation and verification of what it found.
    async fn audit(&self, obligation: &PlannedObligation, index: usize, kept: u32) -> Outcome {
        let mut part = self.part();
        let mut context = self.context(index);
        let prompt = prompts::risk_audit(&context, obligation);
        let rules = BatchRules::for_obligation(obligation);
        let found = self
            .discover(
                &[index],
                Some(obligation.obligation.id),
                &prompt,
                &context,
                &rules,
                kept,
                &mut part,
            )
            .await;
        if let Some(found) = &found {
            self.answer(index, &found.asks, &mut context, &mut part);
        }

        self.verify(&[index], &rules, context, found, &mut part)
            .await;
        part
    }
}
