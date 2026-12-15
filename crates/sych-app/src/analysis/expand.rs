//! Further discovery rounds over one batch (`context.expansion_rounds`). The context asks of
//! the last round are answered first, each operation once per batch; while that added spans,
//! discovery is asked again with them and with what it already proposed. A round is one more search attempt that leaves the
//! verifier its reserve, and a round that fails or finds nothing new keeps what came before.

use sych_core::analysis::{
    AskOperation, Context, Discovered, HistoryRole, expansion, intent, prompts,
};
use sych_core::model::{Ledger, ModelProvider, Prompt};

use super::parts::BatchRules;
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

    /// Discovery of one batch, its context asks answered, and verification.
    pub(super) async fn search(&self, batch: &[usize]) -> Outcome {
        let mut part = self.part();
        let (context, rules) = self.batch_view(batch);
        let base = match self.review_scope {
            ReviewScope::Change => prompts::discovery(
                &context,
                &rules.obligations,
                &rules.preferences,
                &self.title(batch),
            ),
            ReviewScope::Project => prompts::project_discovery(&context, &self.title(batch)),
        };
        let prompt = self.with_prior(
            intent::with_intent(self.hunting(base), self.intent),
            batch,
            &rules,
            HistoryRole::Reviewer,
        );
        let found = self
            .discover(batch, None, &prompt, &context, &rules, 1, &mut part)
            .await;
        self.expand_and_verify(batch, &rules, context, found, &mut part)
            .await;
        part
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
