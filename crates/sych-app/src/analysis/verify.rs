//! Candidate verification pass: bounded context follow-up, recursive half-splitting on
//! truncation/timeout, and verdict validation.

use futures_util::future::LocalBoxFuture;
use sych_core::analysis::{
    Context, ContextAsk, Discovered, HistoryRole, Verified, VerifyInputs, VerifyOutput,
    context_asks, effect_asks, prompts, refuting_asks, validate_verdicts_with_prior,
};
use sych_core::config::Role;
use sych_core::model::{ErrorKind, Ledger, ModelProvider, TaskFailure};
use sych_core::{Candidate, CodeRef, ObligationId, Timestamp, VerificationStatus};

use super::parts::{BatchRules, record};
use super::redo::turned_away;
use super::{Engine, Outcome};

#[derive(Clone, Copy)]
struct VerifyScope<'a> {
    batch: &'a [usize],
    rules: &'a BatchRules<'a>,
    audit: Option<ObligationId>,
    pass_deadline: Option<Timestamp>,
}

impl<P: ModelProvider, L: Ledger> Engine<'_, P, L> {
    /// Verdicts for `found`, shown the names their removed BASE lines lose and where an effect
    /// gone from their files happens now; the verifier's
    /// context asks are answered once and the candidates it left UNRESOLVED are verified again
    /// with the answers.
    pub(super) async fn verify(
        &self,
        batch: &[usize],
        rules: &BatchRules<'_>,
        context: Context,
        found: Option<Discovered>,
        out: &mut Outcome,
    ) {
        self.verify_with_deadline(batch, rules, context, found, None, out)
            .await;
    }

    pub(super) async fn verify_with_deadline(
        &self,
        batch: &[usize],
        rules: &BatchRules<'_>,
        mut context: Context,
        found: Option<Discovered>,
        pass_deadline: Option<Timestamp>,
        out: &mut Outcome,
    ) {
        let Some(found) = found.filter(|f| !f.candidates.is_empty()) else {
            return;
        };
        if !self.verify {
            out.candidates.extend(found.candidates);
            return;
        }

        let scope = VerifyScope {
            batch,
            rules,
            audit: found.audit,
            pass_deadline,
        };
        let anchors: Vec<&CodeRef> = found.candidates.iter().flat_map(|c| &c.anchors).collect();
        // The moves block came with the discovery context this one extends.
        context.add_lost_names(&anchors, &self.snap.manifest, self.snap);
        // Searches, not model calls: where an effect gone from these files happens now.
        let moved = effect_asks(&self.facts.ledger.entries, &found.candidates);
        self.answer(batch[0], &moved, &mut context, out);
        let round = self
            .verify_batch_split(scope, &context, found.candidates.clone(), out)
            .await;
        let (asks, mut verified) = match round {
            Ok(round) => round,
            Err(failure) => {
                for mut candidate in found.candidates {
                    candidate.verification_status = VerificationStatus::Unresolved;
                    candidate
                        .limitations
                        .push(format!("verification failed: {failure:?}"));
                    out.candidates.push(candidate);
                }
                return;
            }
        };
        // As the first round left them, so the second appends to their verdict history.
        let open: Vec<Candidate> = verified
            .candidates
            .iter()
            .filter(|c| c.verification_status == VerificationStatus::Unresolved)
            .cloned()
            .collect();
        // Left open without a question, a claim is still searched for what refutes it.
        let asks = if asks.is_empty() {
            refuting_asks(&open)
        } else {
            asks
        };
        if !asks.is_empty() && !open.is_empty() {
            self.answer(batch[0], &asks, &mut context, out);
            // A failed second round keeps the first verdicts.
            if let Ok((_, again)) = self.verify_batch_split(scope, &context, open, out).await {
                verified
                    .candidates
                    .retain(|c| !again.candidates.iter().any(|a| a.id == c.id));
                verified.candidates.extend(again.candidates);
                verified.findings.extend(again.findings);
            }
        }

        out.candidates.extend(verified.candidates);
        out.findings.extend(verified.findings);
    }

    /// Runs `verify_round` with cooldown retry and recursive half-splitting if a multi-candidate
    /// reply is cut short (`Truncated` or `Timeout`), so a large panel candidate pool does not
    /// fail wholesale on output-token caps.
    fn verify_batch_split<'s>(
        &'s self,
        scope: VerifyScope<'s>,
        context: &'s Context,
        candidates: Vec<Candidate>,
        out: &'s mut Outcome,
    ) -> LocalBoxFuture<'s, Result<(Vec<ContextAsk>, Verified), TaskFailure>> {
        Box::pin(async move {
            let mut attempt_part = self.part();
            let round = match self
                .verify_round(scope, context, candidates.clone(), &mut attempt_part)
                .await
            {
                Err(failure) if turned_away(&failure) && self.rested().await => {
                    out.absorb_cut(attempt_part);
                    let mut retry_part = self.part();
                    let retried = self
                        .verify_round(scope, context, candidates.clone(), &mut retry_part)
                        .await;
                    attempt_part = retry_part;
                    retried
                }
                other => other,
            };

            match round {
                Ok(ok) => {
                    out.absorb(attempt_part);
                    Ok(ok)
                }
                Err(failure)
                    if candidates.len() > 1
                        && matches!(
                            failure,
                            TaskFailure::Truncated
                                | TaskFailure::Provider {
                                    kind: ErrorKind::Timeout,
                                    ..
                                }
                        ) =>
                {
                    out.absorb_cut(attempt_part);
                    let mid = candidates.len() / 2;
                    let right_candidates = candidates[mid..].to_vec();
                    let left_candidates = candidates[..mid].to_vec();
                    let left = self
                        .verify_batch_split(scope, context, left_candidates, out)
                        .await;
                    let right = self
                        .verify_batch_split(scope, context, right_candidates, out)
                        .await;
                    match (left, right) {
                        (Ok((mut la, mut lv)), Ok((ra, rv))) => {
                            for ask in ra {
                                if !la.iter().any(|a| a.operation == ask.operation) {
                                    la.push(ask);
                                }
                            }
                            lv.candidates.extend(rv.candidates);
                            lv.findings.extend(rv.findings);
                            Ok((la, lv))
                        }
                        (Ok((la, mut lv)), Err(err)) => {
                            for mut c in candidates[mid..].iter().cloned() {
                                c.verification_status = VerificationStatus::Unresolved;
                                c.limitations.push(format!("verification failed: {err:?}"));
                                lv.candidates.push(c);
                            }
                            Ok((la, lv))
                        }
                        (Err(err), Ok((ra, mut rv))) => {
                            let mut combined = Verified::default();
                            for mut c in candidates[..mid].iter().cloned() {
                                c.verification_status = VerificationStatus::Unresolved;
                                c.limitations.push(format!("verification failed: {err:?}"));
                                combined.candidates.push(c);
                            }
                            combined.candidates.extend(rv.candidates);
                            combined.findings.append(&mut rv.findings);
                            Ok((ra, combined))
                        }
                        (Err(err), Err(_)) => Err(err),
                    }
                }
                Err(failure) => {
                    out.absorb(attempt_part);
                    Err(failure)
                }
            }
        })
    }

    fn collect_verify_rule_ids(
        &self,
        candidates: &[Candidate],
        audit: Option<ObligationId>,
    ) -> Vec<String> {
        let mut rule_ids: Vec<String> = candidates
            .iter()
            .flat_map(|c| {
                let ob_rules = c.obligation_ids.iter().filter_map(|id| {
                    self.plan
                        .obligations
                        .iter()
                        .find(|o| o.obligation.id == *id)
                        .map(|o| o.obligation.rule_id.clone())
                });
                ob_rules.chain(c.preference_ids.iter().cloned())
            })
            .collect();
        if let Some(audit_id) = audit
            && let Some(ob) = self
                .plan
                .obligations
                .iter()
                .find(|o| o.obligation.id == audit_id)
        {
            rule_ids.push(ob.obligation.rule_id.clone());
        }

        rule_ids.sort();
        rule_ids.dedup();
        rule_ids
    }

    /// One verifier call over `candidates`: the answered asks and the validated verdicts.
    async fn verify_round(
        &self,
        scope: VerifyScope<'_>,
        context: &Context,
        candidates: Vec<Candidate>,
        out: &mut Outcome,
    ) -> Result<(Vec<ContextAsk>, Verified), TaskFailure> {
        let prompt = self.with_prior(
            prompts::verify(
                context,
                &candidates,
                &scope.rules.obligations,
                &scope.rules.preferences,
            ),
            scope.batch,
            scope.rules,
            HistoryRole::Verifier,
        );
        let outcome = match scope.pass_deadline {
            Some(deadline) => {
                self.router
                    .leaving_capped::<VerifyOutput>(
                        Role::Verifier,
                        &prompt,
                        "candidate_verdicts",
                        0,
                        Some(deadline),
                    )
                    .await
            }
            None => {
                self.router
                    .structured::<VerifyOutput>(Role::Verifier, &prompt, "candidate_verdicts")
                    .await
            }
        };
        let rule_ids = self.collect_verify_rule_ids(&candidates, scope.audit);
        record(
            out,
            prompts::VERIFY,
            scope.batch,
            scope.audit,
            rule_ids,
            &outcome,
        );
        let unit_scope = scope
            .batch
            .iter()
            .flat_map(|&i| &self.packets[i].request.review_unit_ids)
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        // The last attempt is the accepted one; a checkpoint answer has none.
        let attempt = outcome.attempts.last().map(|a| a.attempt_id);
        let output = outcome.value?;
        let known: Vec<usize> = candidates.iter().map(|c| c.verdicts.len()).collect();
        let obligation_rules: Vec<_> = self
            .plan
            .obligations
            .iter()
            .map(|o| (o.obligation.id, o.obligation.rule_id.as_str()))
            .collect();
        let prior_suggestions = self.prior_suggestions_for(scope.batch, scope.rules);
        let mut verified = validate_verdicts_with_prior(
            &output,
            candidates,
            &VerifyInputs {
                context,
                reader: self.snap,
                known: &self.known,
                obligations: &obligation_rules,
                scope: &unit_scope,
                prior_suggestions: &prior_suggestions,
            },
        );
        for (candidate, before) in verified.candidates.iter_mut().zip(known) {
            if candidate.verdicts.len() > before
                && let Some(record) = candidate.verdicts.last_mut()
            {
                record.attempt_id = attempt;
            }
        }
        let (asks, _) = context_asks(output.context_requests);
        Ok((asks, verified))
    }
}
