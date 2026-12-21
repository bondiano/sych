//! Packets, model passes and the reduced result of one run.

use std::time::Duration;

use anyhow::Context as _;

use sych_core::analysis::{merge_overlapping, packet_evidence};
use sych_core::architecture;
use sych_core::broker::{
    BrokerInput, EvidencePacket, PacketResolution, SeedMode, build_packets_with_context,
    context_gaps, context_limited, unshown_changes,
};
use sych_core::config::{Budget, Role};
use sych_core::db_schema;
use sych_core::model::{Limits as ModelLimits, Purpose};
use sych_core::scan::scan;
use sych_core::{
    DEFAULT_ATTENTION_THRESHOLD, DiffManifest, Evidence, EvidenceManifest, ExecutionOutcome,
    ExternalInputManifest, Provenance, ReduceInput, ResultId, ReviewResult, ReviewUnitId, RunInfo,
    Timestamp, UsageSummary, finalize, lint_findings, reduce,
};
use sych_storage::{RunHandle, RunLedger, Storage};

use crate::analysis::{DiscoveryScope, Engine, Outcome, PassStatus, ReviewScope};
use crate::backend::Routing;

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
        // The reviewer's primary profile bounds what one discovery call shows.
        let reviewer = (model.plan.chains.get(&Role::Reviewer))
            .and_then(|chain| chain.first())
            .and_then(|name| model.profiles.get(name)?.as_ref().ok());
        let shown = reviewer.and_then(|r| r.max_shown_tokens_per_call);
        let units = reviewer.and_then(|r| r.max_units_per_call);
        let engine = Engine {
            router: model.router(&ledger, run.id, purpose, limits, analysis_deadline, reuse),
            snap: self.snap,
            plan: self.plan,
            packets,
            packet_evidence: &packet_evidence,
            facts: self.facts,
            evidence: &evidence,
            known: self
                .external
                .iter()
                .flat_map(|e| e.code_refs.iter().cloned())
                .collect(),
            batch_tokens: shown.map_or(self.limits.request_tokens, |s| {
                s.min(self.limits.request_tokens)
            }),
            batch_units: units.map_or(if self.project() { 1 } else { usize::MAX }, |u| {
                usize::try_from(u).unwrap_or(usize::MAX)
            }),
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
            intent: self.intent.as_deref(),
            parallel: raw_limits
                .run
                .max_parallel_calls
                .map_or(1, |n| usize::try_from(n).unwrap_or(1)),
            language: self.language,
            fixture_paths: self.fixture_paths,
            security: self.security,
            prior_revision: self.prior_revision,
        };
        let mut outcome = match self.replay {
            Some(frozen) => engine.replay(frozen.to_vec()).await,
            None => engine.run().await,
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

    fn collect_task_gaps(
        &self,
        packets: &[EvidencePacket],
        analysis: Option<&ModelAnalysis>,
    ) -> Vec<String> {
        let mut task_gaps = analysis.map_or_else(Vec::new, |a| a.outcome.gaps.clone());
        task_gaps.extend(self.packet_context_gaps(packets));
        // Only a run whose models searched packets can have missed a changed line in a searched unit.
        if analysis.is_some() {
            let model_manifest = self.model_searched_manifest();
            if !model_manifest.files.is_empty() {
                task_gaps.extend(unshown_changes(&model_manifest, self.plan, packets));
            }
        }

        task_gaps.extend(self.ci_gaps.iter().cloned());
        task_gaps.extend(self.routing_gaps.iter().cloned());
        task_gaps.extend(architecture::gaps(&self.facts.architecture, self.project()));
        task_gaps.extend(db_schema::gaps(&self.facts.db_schema));
        task_gaps
    }

    fn unit_uses_model_packets(&self, unit_id: ReviewUnitId) -> bool {
        match self.discovery_scope {
            DiscoveryScope::AllUnits => true,
            DiscoveryScope::PromptRulesOnly => {
                self.plan
                    .obligations
                    .iter()
                    .any(|o| o.check.is_none() && o.obligation.review_unit_ids.contains(&unit_id))
                    || self
                        .plan
                        .preferences
                        .iter()
                        .any(|p| p.check.is_none() && p.review_unit_ids.contains(&unit_id))
            }
        }
    }

    fn packet_uses_model(&self, packet: &EvidencePacket) -> bool {
        packet.request.obligation_id.is_some()
            || packet
                .request
                .review_unit_ids
                .iter()
                .any(|&u| self.unit_uses_model_packets(u))
    }

    fn packet_context_gaps(&self, packets: &[EvidencePacket]) -> Vec<String> {
        let model_packets: Vec<EvidencePacket> = packets
            .iter()
            .filter(|p| self.packet_uses_model(p))
            .cloned()
            .collect();
        let mut gaps = context_gaps(&model_packets);
        for lint_gap in packets
            .iter()
            .filter(|p| p.request.obligation_id.is_none())
            .flat_map(|p| &p.gaps)
            .filter(|g| g.starts_with("LINT_UNAVAILABLE:"))
        {
            if !gaps.contains(lint_gap) {
                gaps.push(lint_gap.clone());
            }
        }
        gaps
    }

    fn model_searched_manifest(&self) -> DiffManifest {
        if self.discovery_scope == DiscoveryScope::AllUnits && !self.project() {
            return self.snap.manifest.clone();
        }

        let files = self
            .snap
            .manifest
            .files
            .iter()
            .filter(|f| {
                let path = f.new.as_ref().or(f.old.as_ref()).map(|s| &s.path);
                path.is_some_and(|p| {
                    self.plan
                        .scope
                        .units
                        .iter()
                        .any(|u| u.paths.contains(p) && self.unit_uses_model_packets(u.id))
                })
            })
            .cloned()
            .collect();
        DiffManifest {
            files,
            ..self.snap.manifest.clone()
        }
    }

    fn project(&self) -> bool {
        self.snap.snapshot.is_project()
    }

    /// The model's `findings` and the deterministic ones, which stand beside them without a
    /// model: the security scan's and architecture review's. Computed, never written by a model.
    fn with_static(
        &self,
        findings: &[sych_core::Finding],
        now: Timestamp,
    ) -> Vec<sych_core::Finding> {
        let mut out: Vec<_> = findings.to_vec();
        out.extend(self.deterministic.findings.iter().cloned());
        if self.security {
            out.extend(scan(
                &self.snap.manifest,
                self.snap,
                self.fixture_paths,
                self.language,
            ));
        }

        let changed = |path: &str| {
            self.snap
                .manifest
                .files
                .iter()
                .any(|f| f.new.as_ref().is_some_and(|s| s.path.as_str() == path))
        };
        out.extend(architecture::findings(
            &self.facts.architecture,
            self.rules,
            &changed,
            self.project(),
            self.language,
            now,
        ));
        // Without models, nothing else reads the linters in a project review.
        if self.project() {
            out.extend(lint_findings(
                &self.facts.lint,
                &self.snap.manifest,
                self.fixture_paths,
                self.language,
            ));
        }

        out.extend(db_schema::findings(
            &self.facts.db_schema,
            self.rules,
            self.waivers,
            &self.schema_config,
            self.language,
            now,
        ));
        out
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
