//! Further discovery rounds over one batch (`context.expansion_rounds`). The context asks of
//! the last round are answered first, each operation once per batch; while that added spans,
//! discovery is asked again with them and with what it already proposed. A round is one more search attempt that leaves the
//! verifier its reserve, and a round that fails or finds nothing new keeps what came before.

use sych_core::analysis::{
    AskOperation, Context, Discovered, HistoryRole, cluster_candidates, expansion, filter_by_votes,
    intent, prompts,
};
use sych_core::config::AggregationMode;
use sych_core::model::{Ledger, ModelProvider, Prompt};
use sych_core::{Candidate, PreFilterDisposition};

use super::parts::{BatchRules, Task};
use super::{Engine, Outcome, ReviewScope};

/// `more`'s output joins `found`; a claim already proposed in so many words is dropped.
fn join(found: &mut Discovered, more: Discovered) {
    for candidate in more.candidates {
        if !found.candidates.iter().any(|c| c.claim == candidate.claim) {
            found.candidates.push(candidate);
        }
    }
    found.rejected.extend(more.rejected);
    found.rejected_asks.extend(more.rejected_asks);
    for question in more.unresolved_questions {
        if !found.unresolved_questions.contains(&question) {
            found.unresolved_questions.push(question);
        }
    }
    found.asks = more.asks;
}

impl<P: ModelProvider, L: Ledger> Engine<'_, P, L> {
    /// `prompt` of a pass that searches for defects, with the security hunt when the profile is on.
    pub(super) fn hunting(&self, mut prompt: Prompt) -> Prompt {
        if self.security {
            let rule = match self.review_scope {
                ReviewScope::Change => prompts::SECURITY_RULE,
                ReviewScope::Project => prompts::PROJECT_SECURITY_RULE,
            };
            prompt.rules.push(rule.to_owned());
        }

        prompt
    }

    fn discovery_prompt(
        &self,
        batch: &[usize],
        context: &Context,
        rules: &BatchRules<'_>,
    ) -> Prompt {
        let base = match self.review_scope {
            ReviewScope::Change => prompts::discovery(
                context,
                &rules.obligations,
                &rules.preferences,
                &self.title(batch),
            ),
            ReviewScope::Project => prompts::project_discovery(context, &self.title(batch)),
        };
        self.with_prior(
            intent::with_intent(self.hunting(base), self.intent),
            batch,
            rules,
            HistoryRole::Reviewer,
        )
    }

    /// Discovery of one batch, its context asks answered, and verification.
    pub(super) async fn search(&self, batch: &[usize]) -> Outcome {
        if self.panel_active() {
            return self.search_panel(batch).await;
        }

        let mut part = self.part();
        let (context, rules) = self.batch_view(batch);
        let prompt = self.discovery_prompt(batch, &context, &rules);
        let found = self
            .discover(batch, None, &prompt, &context, &rules, 1, &mut part)
            .await;
        self.expand_and_verify(batch, &rules, context, found, &mut part)
            .await;
        part
    }

    /// Multi-reviewer discovery over `batch`: every configured reviewer slot runs independently
    /// up to `parallel` at once, their asks are deduplicated and answered once, pre-filter
    /// provenance is preserved, and surviving candidates are verified.
    async fn search_panel(&self, batch: &[usize]) -> Outcome {
        let mut part = self.part();
        let (mut context, rules) = self.batch_view(batch);
        part.gaps.extend(context.limitations.iter().cloned());
        let prompt = self.discovery_prompt(batch, &context, &rules);

        let slot_tasks: Vec<Task<'_, (u32, String, Option<Discovered>)>> = self
            .router
            .plan
            .reviewer_panel
            .iter()
            .enumerate()
            .map(|(idx, chain)| -> Task<'_, _> {
                let slot = u32::try_from(idx).unwrap_or(u32::MAX);
                let primary = chain.first().cloned().unwrap_or_else(|| "unknown".into());
                let prompt_ref = &prompt;
                let context_ref = &context;
                let rules_ref = &rules;
                Box::pin(async move {
                    let mut slot_part = self.part();
                    let found = self
                        .discover_slot(
                            batch,
                            None,
                            prompt_ref,
                            context_ref,
                            rules_ref,
                            1,
                            Some((slot, chain.as_slice())),
                            &mut slot_part,
                        )
                        .await;
                    (slot_part, (slot, primary, found))
                })
            })
            .collect();

        let results = self.each(slot_tasks).await;
        let mut slot_discoveries: Vec<(u32, Discovered)> = Vec::new();
        for (slot_part, (slot, primary, found)) in results {
            part.absorb(slot_part);
            if let Some(discovered) = found {
                slot_discoveries.push((slot, discovered));
            } else {
                let gap = format!(
                    "reviewer slot {slot} ({primary}) did not complete discovery on packets \
                     {batch:?}"
                );
                if !part.gaps.contains(&gap) {
                    part.gaps.push(gap);
                }
            }
        }

        if slot_discoveries.is_empty() {
            return part;
        }

        // Answer deduplicated context asks across all surviving slots once.
        let mut asked: Vec<AskOperation> = Vec::new();
        let mut asks = Vec::new();
        for (_, d) in &slot_discoveries {
            for ask in &d.asks {
                if !asked.contains(&ask.operation) {
                    asked.push(ask.operation.clone());
                    asks.push(ask.clone());
                }
            }
        }
        let before_spans = context.spans();
        self.answer(batch[0], &asks, &mut context, &mut part);

        // Optional panel expansion rounds when explicitly configured (0 by default).
        if self.panel_expansion_rounds > 0 && context.spans() > before_spans {
            self.panel_expand(
                batch,
                &rules,
                &mut context,
                &mut slot_discoveries,
                &mut asked,
                &mut part,
            )
            .await;
        }

        let all_candidates: Vec<Candidate> = slot_discoveries
            .into_iter()
            .flat_map(|(_, d)| d.candidates)
            .collect();
        self.aggregate_and_verify(batch, &rules, context, all_candidates, &mut part)
            .await;
        part
    }

    async fn panel_expand(
        &self,
        batch: &[usize],
        rules: &BatchRules<'_>,
        context: &mut Context,
        slot_discoveries: &mut [(u32, Discovered)],
        asked: &mut Vec<AskOperation>,
        out: &mut Outcome,
    ) {
        for round in 0..self.panel_expansion_rounds {
            let mut round_asks = Vec::new();
            for (slot, discovered) in slot_discoveries.iter_mut() {
                let chain = &self.router.plan.reviewer_panel[*slot as usize];
                let base = match self.review_scope {
                    ReviewScope::Change => expansion::expansion(
                        context,
                        &rules.obligations,
                        &rules.preferences,
                        &self.title(batch),
                        &discovered.candidates,
                    ),
                    ReviewScope::Project => self.hunting(expansion::project_expansion(
                        context,
                        &self.title(batch),
                        &discovered.candidates,
                    )),
                };
                let exp_prompt = self.with_prior(
                    intent::with_intent(base, self.intent),
                    batch,
                    rules,
                    HistoryRole::Reviewer,
                );
                if let Some(more) = self
                    .discover_slot(
                        batch,
                        None,
                        &exp_prompt,
                        context,
                        rules,
                        1,
                        Some((*slot, chain.as_slice())),
                        out,
                    )
                    .await
                {
                    round_asks.extend(more.asks.iter().cloned());
                    join(discovered, more);
                }
            }
            round_asks.retain(|a| !asked.contains(&a.operation));
            asked.extend(round_asks.iter().map(|a| a.operation.clone()));
            let shown = context.spans();
            self.answer(batch[0], &round_asks, context, out);
            if round + 1 == self.panel_expansion_rounds || context.spans() == shown {
                break;
            }
        }
    }

    /// Clusters raw multi-reviewer candidates, applies any configured pre-filter while retaining
    /// provenance, and verifies surviving candidates.
    pub(super) async fn aggregate_and_verify(
        &self,
        batch: &[usize],
        rules: &BatchRules<'_>,
        context: Context,
        mut candidates: Vec<Candidate>,
        out: &mut Outcome,
    ) {
        if candidates.is_empty() {
            return;
        }

        let to_verify = match self.aggregation_mode {
            AggregationMode::Evidence => {
                cluster_candidates(&mut candidates);
                for candidate in &mut candidates {
                    candidate.pre_filter = Some(PreFilterDisposition::Kept);
                }
                candidates
            }
            AggregationMode::VoteThenEvidence => {
                let threshold = self.min_votes.unwrap_or(1);
                let (kept, filtered) = filter_by_votes(candidates, threshold);
                out.candidates.extend(filtered);
                kept
            }
        };

        if to_verify.is_empty() {
            return;
        }

        let found = Discovered {
            batch: batch.to_vec(),
            candidates: to_verify,
            ..Discovered::default()
        };
        self.verify(batch, rules, context, Some(found), out).await;
    }

    /// `found`'s rounds, then verification of everything they found.
    pub(super) async fn expand_and_verify(
        &self,
        batch: &[usize],
        rules: &BatchRules<'_>,
        mut context: Context,
        found: Option<Discovered>,
        out: &mut Outcome,
    ) {
        // A span of the batch that could not be read back went unseen by the search.
        out.gaps.extend(context.limitations.iter().cloned());
        let found = self.expand(batch, rules, &mut context, found, out).await;
        self.verify(batch, rules, context, found, out).await;
    }

    /// Answers `found`'s asks into `context` and runs the further rounds they earn.
    async fn expand(
        &self,
        batch: &[usize],
        rules: &BatchRules<'_>,
        context: &mut Context,
        found: Option<Discovered>,
        out: &mut Outcome,
    ) -> Option<Discovered> {
        let mut found = found?;
        let mut asks = found.asks.clone();
        let mut asked: Vec<AskOperation> = Vec::new();
        for round in 0..=self.expansion_rounds {
            // An ask answered in an earlier round shows nothing new.
            asks.retain(|a| !asked.contains(&a.operation));
            asked.extend(asks.iter().map(|a| a.operation.clone()));
            let shown = context.spans();
            self.answer(batch[0], &asks, context, out);
            if round == self.expansion_rounds || context.spans() == shown {
                break;
            }

            let base = match self.review_scope {
                ReviewScope::Change => expansion::expansion(
                    context,
                    &rules.obligations,
                    &rules.preferences,
                    &self.title(batch),
                    &found.candidates,
                ),
                ReviewScope::Project => self.hunting(expansion::project_expansion(
                    context,
                    &self.title(batch),
                    &found.candidates,
                )),
            };
            let prompt = self.with_prior(
                intent::with_intent(base, self.intent),
                batch,
                rules,
                HistoryRole::Reviewer,
            );
            let Some(more) = self
                .discover(batch, None, &prompt, context, rules, 1, out)
                .await
            else {
                break;
            };
            asks.clone_from(&more.asks);
            join(&mut found, more);
        }
        Some(found)
    }
}
