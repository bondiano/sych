//! The individual model passes; each records its attempts and leaves a gap when it fails.

use sych_core::analysis::{
    AssessmentOutput, AssessmentRecord, Context, ContextAsk, Discovered, DiscoveryOutput,
    HistoryRole, ReviewOutput, drop_fixture_claims, intent, not_assessed, prompts,
    unseen_violation, validate_assessment, validate_discovery,
};
use sych_core::broker::{Ops, REQUIRED_OVER_BUDGET, unseen_spans};
use sych_core::config::Role;
use sych_core::model::{
    HopOutcome, Ledger, MODEL_QUOTA_EXHAUSTED, ModelProvider, Prompt, RoutedOutcome, TaskFailure,
};
use sych_core::{CandidateProvenance, ObligationId, PlannedObligation};

use super::parts::{BatchRules, note, record};
use super::redo::turned_away_pass;
use super::{AskAnswer, Engine, MAX_REFS_PER_ANSWER, Outcome, Pass, PassStatus};

pub(super) const QUOTA_MESSAGE: &str = "Model usage limit reached. Increase the provider limit or top up your balance, then rerun the review.";

/// The finalization of an obligation whose assessment call failed.
pub(super) fn failed(planned: &PlannedObligation, failure: &TaskFailure) -> AssessmentRecord {
    match failure {
        failure if failure.quota_exhausted() => {
            not_assessed(planned, MODEL_QUOTA_EXHAUSTED, QUOTA_MESSAGE)
        }
        TaskFailure::Budget { denied } => not_assessed(
            planned,
            "BUDGET_EXHAUSTED",
            &format!("assessment not run: {denied:?}"),
        ),
        failure => not_assessed(
            planned,
            "MODEL_FAILED",
            &format!("assessment failed: {failure:?}"),
        ),
    }
}

impl<P: ModelProvider, L: Ledger> Engine<'_, P, L> {
    /// One assessment per chunk of the obligation, each leaving `kept` attempts to later
    /// passes; `context_limited` merges them.
    pub(super) async fn assess(&self, planned: &PlannedObligation, kept: u32, out: &mut Outcome) {
        let id = planned.obligation.id;
        let chunks: Vec<usize> = self.verification_packets(id).collect();
        for index in chunks {
            let mut part = self.part();
            self.assess_chunk(planned, index, kept, &mut part).await;
            // Turned away by the provider, it is asked once more after the cooldown.
            if turned_away_pass(&part, &[prompts::ASSESSMENT]) && self.rested().await {
                out.absorb_cut(part);
                self.assess_chunk(planned, index, kept, out).await;
            } else {
                out.absorb(part);
            }
        }
    }

    async fn assess_chunk(
        &self,
        planned: &PlannedObligation,
        index: usize,
        kept: u32,
        out: &mut Outcome,
    ) {
        let id = planned.obligation.id;
        let packet = &self.packets[index];
        if packet
            .excluded
            .iter()
            .any(|e| e.reason == REQUIRED_OVER_BUDGET)
        {
            // `context_limited` makes it UNKNOWN anyway; no call is spent on it.
            out.record.passes.push(Pass {
                template: prompts::ASSESSMENT.into(),
                packets: vec![index],
                obligation_id: Some(id),
                rule_ids: vec![planned.obligation.rule_id.clone()],
                status: PassStatus::Skipped {
                    reason: "a required span is over the context budget".into(),
                },
                attempt_ids: Vec::new(),
                reused_from: None,
                saved: None,
                checkpoint_error: None,
            });
            return;
        }

        let context = self.context(index);
        let rules = BatchRules::for_obligation(planned);
        let prompt = self.with_prior(
            prompts::assessment(&context, planned),
            &[index],
            &rules,
            HistoryRole::Reviewer,
        );
        let outcome = self
            .router
            .leaving::<AssessmentOutput>(Role::Reviewer, &prompt, "obligation_assessment", kept)
            .await;
        record(
            out,
            prompts::ASSESSMENT,
            &[index],
            Some(id),
            vec![planned.obligation.rule_id.clone()],
            &outcome,
        );
        let record = match outcome.value {
            Ok(output) => self.checked(validate_assessment(
                output, planned, "ob-1", &context, self.snap,
            )),
            Err(failure) => failed(planned, &failure),
        };
        out.assessments.push(record.assessment.clone());
        out.record.assessments.push(record);
    }

    /// `record` with a violation that rests only on unseen changed code made UNKNOWN.
    pub(super) fn checked(&self, record: AssessmentRecord) -> AssessmentRecord {
        unseen_violation(record, &unseen_spans(&self.facts.syntax))
    }

    /// One call for discovery over `batch` and the assessments of `rules.obligations[assessed]`,
    /// leaving `kept` attempts to later passes; its asks are answered later, by [`Engine::expand`].
    pub(super) async fn review(
        &self,
        batch: &[usize],
        rules: &BatchRules<'_>,
        assessed: &[usize],
        context: Context,
        kept: u32,
        out: &mut Outcome,
    ) -> (Context, Option<Discovered>) {
        let prompt = self.with_prior(
            intent::with_intent(
                self.hunting(prompts::review(
                    &context,
                    &rules.obligations,
                    &rules.preferences,
                    assessed,
                    &self.title(batch),
                )),
                self.intent,
            ),
            batch,
            rules,
            HistoryRole::Reviewer,
        );
        // A cut multi-unit review is split by the engine instead of asked again.
        let router = &self.router;
        let outcome = if batch.len() > 1 {
            router
                .splittable::<ReviewOutput>(Role::Reviewer, &prompt, "review", kept)
                .await
        } else {
            router
                .leaving::<ReviewOutput>(Role::Reviewer, &prompt, "review", kept)
                .await
        };
        record(
            out,
            prompts::REVIEW,
            batch,
            None,
            rules.all_rule_ids(),
            &outcome,
        );
        let provenance = self.proposer_provenance(0, Role::Reviewer, &outcome);
        let (assessments, discovery) = match outcome.value {
            Ok(output) => {
                let (assessments, discovery) = output.split();
                (Ok(assessments), Some(discovery))
            }
            Err(failure) => (Err(failure), None),
        };
        for &i in assessed {
            let (planned, ob) = (rules.obligations[i], format!("ob-{}", i + 1));
            let record = match &assessments {
                Ok(list) => {
                    let mut found = list.iter().filter(|a| a.obligation_id == ob);
                    match (found.next(), found.next()) {
                        (Some(a), None) => self.checked(validate_assessment(
                            a.clone(),
                            planned,
                            &ob,
                            &context,
                            self.snap,
                        )),
                        // Naming what was answered tells an omission from a repeat or a wrong id.
                        _ => not_assessed(
                            planned,
                            "MODEL_FAILED",
                            &format!(
                                "{ob} has no single assessment; the answer assessed {:?}",
                                list.iter()
                                    .map(|a| a.obligation_id.as_str())
                                    .collect::<Vec<_>>()
                            ),
                        ),
                    }
                }
                Err(failure) => failed(planned, failure),
            };
            out.assessments.push(record.assessment.clone());
            out.record.assessments.push(record);
        }
        let ids = rules.obligation_ids();
        let prefs = rules.preference_ids();
        let key = format!("{}:{batch:?}", prompts::REVIEW);
        let found = discovery.map(|d| {
            let mut found = Discovered {
                batch: batch.to_vec(),
                slot: Some(0),
                profile: Some(provenance.profile.clone()),
                model: provenance.model.clone(),
                ..drop_fixture_claims(
                    validate_discovery(d, &key, &context, &ids, &prefs, self.snap),
                    self.fixture_paths,
                )
            };
            for candidate in &mut found.candidates {
                candidate.provenance = Some(provenance.clone());
            }
            found
        });
        if let Some(found) = &found {
            note(found, out);
        }

        (context, found)
    }

    fn proposer_provenance<T>(
        &self,
        slot: u32,
        role: Role,
        outcome: &RoutedOutcome<T>,
    ) -> CandidateProvenance {
        if let Some(attempt) = outcome.attempts.last() {
            return CandidateProvenance {
                slot,
                profile: attempt.profile.clone(),
                model: attempt
                    .resolved_model
                    .clone()
                    .or_else(|| Some(attempt.requested_model.clone())),
                attempt_id: Some(attempt.attempt_id),
            };
        }

        if let Some(hop) = outcome
            .hops
            .iter()
            .rev()
            .find(|h| matches!(h.outcome, HopOutcome::Reused { .. }))
        {
            let model = self
                .router
                .hops
                .get(&hop.profile)
                .and_then(|r| r.as_ref().ok())
                .map(|h| h.route.model.clone());
            return CandidateProvenance {
                slot,
                profile: hop.profile.clone(),
                model,
                attempt_id: None,
            };
        }

        let profile = self
            .router
            .plan
            .chains
            .get(&role)
            .and_then(|c| c.first())
            .cloned()
            .unwrap_or_else(|| "unknown".into());
        let model = self
            .router
            .hops
            .get(&profile)
            .and_then(|r| r.as_ref().ok())
            .map(|h| h.route.model.clone());
        CandidateProvenance {
            slot,
            profile,
            model,
            attempt_id: None,
        }
    }

    /// A search over `batch` that leaves `kept` attempts to later passes.
    #[allow(clippy::too_many_arguments)] // one search with its scope and reserve
    pub(super) async fn discover(
        &self,
        batch: &[usize],
        obligation: Option<ObligationId>,
        prompt: &Prompt,
        context: &Context,
        rules: &BatchRules<'_>,
        kept: u32,
        out: &mut Outcome,
    ) -> Option<Discovered> {
        self.discover_slot(batch, obligation, prompt, context, rules, kept, None, out)
            .await
    }

    /// A search over `batch` for either the default role chain (`slot: None`) or an explicit
    /// reviewer panel slot (`slot: Some((slot_index, chain))`).
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn discover_slot(
        &self,
        batch: &[usize],
        obligation: Option<ObligationId>,
        prompt: &Prompt,
        context: &Context,
        rules: &BatchRules<'_>,
        kept: u32,
        slot: Option<(u32, &[String])>,
        out: &mut Outcome,
    ) -> Option<Discovered> {
        // The obligation-bound search is the high-risk audit; it may escalate to premium.
        let role = if obligation.is_some() {
            Role::RiskAuditor
        } else {
            Role::Reviewer
        };
        let router = &self.router;
        // A cut multi-unit search is split by the engine instead of asked again.
        let outcome = match (slot, batch.len() > 1) {
            (Some((idx, chain)), true) => {
                router
                    .splittable_chain::<DiscoveryOutput>(
                        role,
                        chain,
                        Some(idx),
                        prompt,
                        "discovery",
                        kept,
                    )
                    .await
            }
            (Some((idx, chain)), false) => {
                router
                    .leaving_chain::<DiscoveryOutput>(
                        role,
                        chain,
                        Some(idx),
                        prompt,
                        "discovery",
                        kept,
                    )
                    .await
            }
            (None, true) => {
                router
                    .splittable::<DiscoveryOutput>(role, prompt, "discovery", kept)
                    .await
            }
            (None, false) => {
                router
                    .leaving::<DiscoveryOutput>(role, prompt, "discovery", kept)
                    .await
            }
        };
        record(
            out,
            &prompt.template,
            batch,
            obligation,
            rules.all_rule_ids(),
            &outcome,
        );
        let slot_index = slot.map_or(0, |(idx, _)| idx);
        let key = match slot {
            Some((idx, _)) => format!("{}:{batch:?}:slot{idx}", prompt.template),
            None => format!("{}:{batch:?}", prompt.template),
        };
        let ids = rules.obligation_ids();
        let prefs = rules.preference_ids();
        let provenance = self.proposer_provenance(slot_index, role, &outcome);
        let mut found = Discovered {
            batch: batch.to_vec(),
            audit: obligation,
            slot: Some(slot_index),
            profile: Some(provenance.profile.clone()),
            model: provenance.model.clone(),
            ..drop_fixture_claims(
                validate_discovery(outcome.value.ok()?, &key, context, &ids, &prefs, self.snap),
                self.fixture_paths,
            )
        };
        for candidate in &mut found.candidates {
            candidate.provenance = Some(provenance.clone());
        }
        note(&found, out);
        Some(found)
    }

    /// Answers valid asks through the broker's typed operations; answers become spans.
    pub(super) fn answer(
        &self,
        index: usize,
        asks: &[ContextAsk],
        context: &mut Context,
        out: &mut Outcome,
    ) {
        let generated = self.snap.manifest.hidden_paths();
        let ops = Ops {
            facts: &self.facts.semantic,
            evidence: self.evidence,
            reader: self.snap,
            generated: &generated,
        };
        for ask in asks {
            let answered = ask.answer(&ops, context, MAX_REFS_PER_ANSWER);
            out.record.answers.push(AskAnswer {
                packet: index,
                question: ask.question.clone(),
                operation: ask.operation.clone(),
                status: answered.status,
                refs: answered.refs,
                limitations: answered.limitations,
            });
        }
    }
}
