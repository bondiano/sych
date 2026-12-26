//! Packets, model passes and the reduced result of one run.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;

use sych_adapters::git::LocalSnapshot;
use sych_core::analysis::{Discovered, merge_overlapping, packet_evidence};
use sych_core::broker::{
    BrokerInput, EvidencePacket, PacketResolution, SeedMode, build_packets_with_context,
    context_limited,
};
use sych_core::config::{Budget, Role};
use sych_core::eval_quality::VerificationStageCase;
use sych_core::model::{Limits as ModelLimits, Purpose};
use sych_core::{
    Candidate, CandidateId, CandidateProvenance, CodeRef, VerificationStatus, derived_uuid,
};
use sych_core::{
    DEFAULT_ATTENTION_THRESHOLD, Evidence, EvidenceManifest, ExecutionOutcome,
    ExternalInputManifest, Provenance, ReduceInput, ResultId, ReviewResult, RunInfo, Timestamp,
    UsageSummary, finalize, reduce,
};
use sych_storage::{RunHandle, RunLedger, Storage};

use crate::analysis::{DiscoveryScope, Engine, Outcome, PassStatus, ReviewScope};
use crate::backend::{Resolved, Routing};

use super::checkpoints;
use super::project;
use super::routing;
use super::session::Session;
use super::usage::usage;

impl Session<'_> {
    fn purpose(&self) -> Purpose {
        if self.project() {
            Purpose::Project
        } else {
            Purpose::Analysis
        }
    }

    fn run_budget(&self) -> Budget {
        ModelLimits::new(self.budgets, self.purpose()).run
    }
}

/// Tightest `max_shown_tokens_per_call` and `max_units_per_call` across the active reviewer
/// profile or panel slots.
fn discovery_bounds(model: &Routing, request_tokens: u32, project: bool) -> (u32, usize) {
    let primaries: Vec<&Resolved> = if model.plan.reviewer_panel.len() > 1 {
        model
            .plan
            .reviewer_panel
            .iter()
            .filter_map(|chain| chain.first())
            .filter_map(|name| model.profiles.get(name)?.as_ref().ok())
            .collect()
    } else {
        (model.plan.chains.get(&Role::Reviewer))
            .and_then(|chain| chain.first())
            .and_then(|name| model.profiles.get(name)?.as_ref().ok())
            .into_iter()
            .collect()
    };
    let shown = primaries
        .iter()
        .filter_map(|r| r.max_shown_tokens_per_call)
        .min();
    let units = primaries.iter().filter_map(|r| r.max_units_per_call).min();
    let batch_tokens = shown.map_or(request_tokens, |s| s.min(request_tokens));
    let batch_units = units.map_or(if project { 1 } else { usize::MAX }, |u| {
        usize::try_from(u).unwrap_or(usize::MAX)
    });
    (batch_tokens, batch_units)
}

impl Session<'_> {
    pub(super) fn packets(&self, run: &RunHandle) -> Vec<EvidencePacket> {
        let head_compiled = self
            .facts
            .ci
            .iter()
            .any(|r| r.compiled(&self.snap.snapshot));
        let seed_mode = if self.project() {
            SeedMode::WholeFile
        } else {
            SeedMode::DiffHunks
        };
        let build = |limits| {
            build_packets_with_context(
                &BrokerInput {
                    run_id: run.id,
                    snapshot_id: &self.snap.snapshot.id,
                    policy_snapshot_id: &self.policy.id,
                    access_scope: &self.snap.snapshot.repository,
                    plan: self.plan,
                    manifest: &self.snap.manifest,
                    facts: &self.facts.semantic,
                    syntax: &self.facts.syntax,
                    ci: &self.facts.ci,
                    head_compiled,
                    ledger: &self.facts.ledger,
                    lint: &self.facts.lint,
                    architecture: &self.facts.architecture,
                    db_schema: &self.facts.db_schema,
                    error_contracts: self.facts.error_contracts.as_ref(),
                    deploy_context: self.facts.deploy_context.as_ref(),
                    invariants: self.facts.invariants.as_deref(),
                    limits,
                    seed_mode,
                },
                self.snap,
                &self.related,
            )
        };
        let mut packets = build(self.limits);
        let cap = self.run_budget().max_input_tokens;
        if let Some(fitted) = cap.and_then(|cap| {
            let model_packets: Vec<EvidencePacket> = packets
                .iter()
                .filter(|p| self.packet_uses_model(p))
                .cloned()
                .collect();
            self.limits.fit_run(&model_packets, cap)
        }) {
            tracing::info!(
                request_tokens = fitted.request_tokens,
                unit_tokens = fitted.unit_tokens,
                "context compressed to fit the run input budget"
            );
            packets = build(fitted);
        }

        tracing::info!(
            packets = packets.len(),
            partial = packets
                .iter()
                .filter(|p| p.resolution != PacketResolution::Satisfied)
                .count(),
            "context packets built"
        );
        packets
    }

    /// Model passes over the packets; the source each packet shows becomes evidence.
    pub(super) async fn analyze(
        &self,
        storage: &Storage,
        run: &RunHandle,
        model: &Routing,
        packets: &[EvidencePacket],
    ) -> anyhow::Result<ModelAnalysis> {
        let packet_evidence = packets
            .iter()
            .map(|p| packet_evidence(p, &self.snap.snapshot, self.now))
            .collect::<Result<Vec<_>, _>>()
            .context("cannot hash packets")?;
        let purpose = self.purpose();
        let raw_limits = ModelLimits::new(self.budgets, purpose);
        // Leave one attempt for the bounded project synthesis call inside `budgets.project`.
        let limits = if self.project() && raw_limits.run.max_attempts.is_some_and(|cap| cap >= 4) {
            raw_limits.reserving(1)
        } else {
            raw_limits
        };
        let (deadline, analysis_deadline) = self.analysis_deadlines(&raw_limits);
        let evidence: Vec<Evidence> = self.evidence().chain(&packet_evidence).cloned().collect();
        let reuse = checkpoints::parent(storage, run, self.parent.run()).await;
        tracing::info!(reusable = reuse.len(), "parent checkpoints read");
        let ledger = RunLedger::new(storage, run, Timestamp::now);
        let (batch_tokens, batch_units) =
            discovery_bounds(model, self.limits.request_tokens, self.project());
        let engine = Engine {
            router: model.router(&ledger, run.id, purpose, limits, analysis_deadline, reuse),
            snap: self.snap,
            plan: self.plan,
            packets,
            packet_evidence: &packet_evidence,
            facts: &self.facts,
            evidence: &evidence,
            known: self
                .external
                .iter()
                .flat_map(|e| e.code_refs.iter().cloned())
                .collect(),
            batch_tokens,
            batch_units,
            risk_audit: self.risk_audit && !self.project(),
            verify: self.verify,
            discovery_scope: if self.project() {
                DiscoveryScope::AllUnits
            } else {
                self.discovery_scope
            },
            review_scope: if self.project() {
                ReviewScope::Project
            } else {
                ReviewScope::Change
            },
            expansion_rounds: if self.project() {
                0
            } else {
                self.expansion_rounds
            },
            aggregation_mode: model.aggregation_mode,
            min_votes: model.min_votes,
            panel_expansion_rounds: if self.project() {
                0
            } else {
                model.panel_expansion_rounds
            },
            intent: self.intent.as_deref(),
            parallel: raw_limits
                .run
                .max_parallel_calls
                .map_or(1, |n| usize::try_from(n).unwrap_or(1)),
            language: self.language,
            fixture_paths: self.fixture_paths,
            security: self.security,
            prior_revision: self.prior_revision,
            invariants: self.invariants.clone(),
            execution: self.execution,
            fork: self.fork,
            isolated_runner: self.isolated_runner.clone(),
            cancel_flag: Some(Arc::clone(&self.cancel_flag)),
        };
        let mut outcome = if let Some(stage_case) = self.verification_stage_case {
            let frozen = resolve_stage_verification_case(self.snap, packets, stage_case)?;
            engine.replay(frozen).await
        } else if let Some(frozen) = self.replay {
            engine.replay(frozen.to_vec()).await
        } else {
            engine.run().await
        };
        log_analysis_outcome(run, model, &mut outcome);
        Ok(ModelAnalysis {
            outcome,
            packet_evidence,
            deadline,
        })
    }

    pub(super) fn result(
        &self,
        run: &RunHandle,
        parent_result_id: Option<ResultId>,
        packets: &[EvidencePacket],
        analysis: Option<&ModelAnalysis>,
    ) -> anyhow::Result<(
        ExternalInputManifest,
        EvidenceManifest,
        ReviewResult,
        Vec<Evidence>,
    )> {
        let (plan, policy, now) = (self.plan, self.policy, self.now);
        let mut routing_info = self.routing.clone();
        if let (Some(routing_info), Some(a)) = (routing_info.as_mut(), analysis) {
            routing::record_analysis_budget_skips(routing_info, &a.outcome.record);
        }

        let budget_exhausted = routing_info.as_ref().is_some_and(|r| r.budget_exhausted);
        let outcome = execution_outcome(plan.limit_reached, budget_exhausted, analysis);
        let external = ExternalInputManifest::freeze(
            &plan.source_snapshot_id,
            &policy.id,
            &self.external,
            now,
        )?;
        let mut all: Vec<Evidence> = self
            .evidence()
            .chain(analysis.iter().flat_map(|a| &a.packet_evidence))
            .chain(analysis.iter().flat_map(|a| &a.outcome.extra_evidence))
            .cloned()
            .collect();
        // The manifest's order, which `show` reads the evidence back in.
        all.sort_by_key(|e| e.id);
        let evidence = EvidenceManifest::freeze(&external, &all, now)?;
        let (assessments, findings, candidates, usage, adapters) = match analysis {
            Some(a) => (
                a.outcome.assessments.clone(),
                a.outcome.findings.as_slice(),
                a.outcome.candidates.as_slice(),
                usage(&a.outcome.record),
                a.outcome
                    .record
                    .routes
                    .iter()
                    .map(|r| format!("{}:{}", r.profile, r.model))
                    .collect(),
            ),
            None => (
                self.script.assessments.clone(),
                &[][..],
                &[][..],
                UsageSummary::default(),
                vec!["fake".into()],
            ),
        };
        let mut all_assessments = self.deterministic.assessments.clone();
        all_assessments.extend(assessments);
        let assessments = context_limited(plan, packets, all_assessments);
        let task_gaps = self.collect_task_gaps(packets, analysis);
        let mut questions = self.deterministic.questions.clone();
        if let Some(a) = analysis {
            questions.extend(a.outcome.questions.iter().cloned());
        }

        let mut model_findings = findings.to_vec();
        if !self.kept_check_findings.is_empty() {
            model_findings.extend(self.kept_check_findings.iter().cloned());
            model_findings = merge_overlapping(model_findings);
        }

        if let Some(meta) = &self.project_meta
            && !self.prior_model_findings.is_empty()
        {
            model_findings.extend(project::carry_forward_findings(
                self.snap,
                &meta.carried_forward,
                &self.prior_model_findings,
            ));
            model_findings = merge_overlapping(model_findings);
        }

        let findings = self.with_static(&model_findings, now);

        let reduced = reduce(&ReduceInput {
            plan,
            assessments: &assessments,
            evidence: &all,
            findings: &findings,
            candidates,
            task_gaps: &task_gaps,
            questions: &questions,
            outcome,
            attention_threshold: DEFAULT_ATTENTION_THRESHOLD,
            now,
            block_on: self.block_on,
        });
        let info = RunInfo {
            run_id: run.id,
            result_id: ResultId::new_v7(),
            review_revision: run.generation,
            parent_result_id,
            usage,
            provenance: Provenance {
                engine_version: format!("{}+{}", env!("CARGO_PKG_VERSION"), crate::BUILD_COMMIT),
                model_adapters: adapters,
            },
            created_at: now,
            language: self.language,
            target: self.target.clone(),
            routing: routing_info,
        };
        let mut result = finalize(info, plan, policy, &evidence, outcome, reduced);
        result.project_review.clone_from(&self.project_meta);
        result
            .kept_check_results
            .clone_from(&self.kept_check_results);
        Ok((external, evidence, result, all))
    }
}

pub(super) struct ModelAnalysis {
    pub(super) outcome: Outcome,
    pub(super) packet_evidence: Vec<Evidence>,
    pub(super) deadline: Option<Timestamp>,
}

fn log_analysis_outcome(run: &RunHandle, model: &Routing, outcome: &mut Outcome) {
    for route in &mut outcome.record.routes {
        if let Some(Ok(r)) = model.profiles.get(&route.profile) {
            route.reasoning_effort = r.reasoning_effort;
            route.upstreams.clone_from(&r.upstreams);
        }
    }
    tracing::info!(
        attempts = outcome.record.attempts.len(),
        assessments = outcome.assessments.len(),
        candidates = outcome.candidates.len(),
        findings = outcome.findings.len(),
        limit_reached = outcome.limit_reached,
        reused = outcome
            .record
            .passes
            .iter()
            .filter(|p| p.reused_from.is_some())
            .count(),
        "model analysis finished"
    );
    for pass in &outcome.record.passes {
        if let Some(error) = &pass.checkpoint_error {
            tracing::warn!(run = %run.id, template = %pass.template, %error, "checkpoint not kept");
        }
    }
}

impl Session<'_> {
    fn analysis_deadlines(
        &self,
        raw_limits: &ModelLimits,
    ) -> (Option<Timestamp>, Option<Timestamp>) {
        let started = Timestamp::now();
        let deadline = raw_limits
            .run
            .active_deadline_seconds
            .and_then(|s| started.checked_add(Duration::from_secs(s.into())).ok());
        // Reserve 90s inside `budgets.project.active_deadline_seconds` for the final synthesis call.
        let analysis_deadline = if self.project()
            && raw_limits
                .run
                .active_deadline_seconds
                .is_some_and(|s| s >= 240)
        {
            deadline.and_then(|d| d.checked_sub(Duration::from_secs(90)).ok())
        } else {
            deadline
        };
        (deadline, analysis_deadline)
    }
}

fn execution_outcome(
    plan_limit_reached: bool,
    budget_exhausted: bool,
    analysis: Option<&ModelAnalysis>,
) -> ExecutionOutcome {
    match analysis.map(|a| &a.outcome) {
        _ if plan_limit_reached || budget_exhausted => ExecutionOutcome::LimitReached,
        Some(a) if a.limit_reached => ExecutionOutcome::LimitReached,
        Some(a)
            if a.record
                .passes
                .iter()
                .any(|p| matches!(p.status, PassStatus::Failed { .. })) =>
        {
            ExecutionOutcome::RetriesExhausted
        }
        _ => ExecutionOutcome::PlanExecuted,
    }
}

/// Resolves a versioned [`VerificationStageCase`] against this case's pinned [`LocalSnapshot`]
/// and built [`EvidencePacket`]s so the production verifier evaluates the exact fixed candidates
/// against the case's own evidence with zero discovery calls.
fn resolve_stage_verification_case(
    snap: &LocalSnapshot,
    packets: &[EvidencePacket],
    stage_case: &VerificationStageCase,
) -> anyhow::Result<Vec<Discovered>> {
    if packets.is_empty() {
        anyhow::bail!(
            "case `{}` has no context packets to replay verification candidates",
            stage_case.case_id
        );
    }

    let mut by_batch: BTreeMap<Vec<usize>, Vec<Candidate>> = BTreeMap::new();
    for (idx, sym) in stage_case.candidates.iter().enumerate() {
        let mut anchors: Vec<CodeRef> = Vec::with_capacity(sym.anchors.len());
        for loc in &sym.anchors {
            let code_ref = snap
                .code_ref(loc.side, &loc.path, loc.start_line, loc.end_line)
                .map_err(|e| {
                    anyhow::anyhow!(
                        "case `{}` candidate `{}` anchor `{}:{}-{}`: {e}",
                        stage_case.case_id,
                        sym.id,
                        loc.path,
                        loc.start_line,
                        loc.end_line
                    )
                })?;
            anchors.push(code_ref);
        }

        let mut batch: Vec<usize> = packets
            .iter()
            .enumerate()
            .filter_map(|(pi, packet)| {
                let touches = packet.fragments.iter().any(|frag| {
                    anchors
                        .iter()
                        .any(|anchor| frag.code_ref.path == anchor.path)
                });
                touches.then_some(pi)
            })
            .collect();
        if batch.is_empty() {
            batch.push(0);
        }

        let provenance = sym.provenance_slot.map(|slot| CandidateProvenance {
            slot,
            profile: sym
                .provenance_profile
                .clone()
                .unwrap_or_else(|| "stage-input".into()),
            model: sym.provenance_model.clone(),
            attempt_id: None,
        });
        let candidate = Candidate {
            id: CandidateId(derived_uuid(&[
                "stage_verification",
                &stage_case.case_id,
                &sym.id,
                &idx.to_string(),
            ])),
            origin: sych_core::CandidateOrigin::Model,
            category: sym.category,
            proposed_severity: sym.proposed_severity,
            claim: sym.claim.clone(),
            causal_chain: sym.causal_chain.clone(),
            anchors,
            consequences: if sym.consequence.is_empty() {
                Vec::new()
            } else {
                vec![sym.consequence.clone()]
            },
            conditions: sym.conditions.clone(),
            refutation: sym.disproof_question.clone(),
            evidence_ids: Vec::new(),
            obligation_ids: Vec::new(),
            preference_ids: Vec::new(),
            verification_status: VerificationStatus::Pending,
            limitations: Vec::new(),
            verdicts: Vec::new(),
            provenance,
            cluster_id: None,
            supporters: Vec::new(),
            pre_filter: None,
            invariant: None,
        };
        by_batch.entry(batch).or_default().push(candidate);
    }

    Ok(by_batch
        .into_iter()
        .map(|(batch, candidates)| Discovered {
            batch,
            candidates,
            ..Discovered::default()
        })
        .collect())
}
