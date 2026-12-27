//! Independent passes run `parallel` at a time, each into its own part of the outcome; the
//! parts are merged in the order the passes were planned, so the result does not depend on
//! which call returns first. The ledger reserves every attempt atomically, so concurrent
//! calls share the run budget as sequential ones do.

use futures_util::future::LocalBoxFuture;
use futures_util::stream::{self, StreamExt};
use sych_core::analysis::{
    CANDIDATE_OVERFLOW, Context, Discovered, HistoryRole, PriorFindingSummary, add_ci_checks,
    add_deploy_context, matched_prior_suggestions, with_prior_revision,
};
use sych_core::broker::{EvidencePacket, REQUIRED_OVER_BUDGET};
use sych_core::model::{
    Ledger, MODEL_QUOTA_EXHAUSTED, ModelProvider, Prompt, RoutedOutcome, TaskFailure,
};
use sych_core::{
    CodeRef, ObligationId, PlannedObligation, PlannedPreference, RepoPath, ReviewUnitId,
    SchemaVersion,
};

use super::passes::QUOTA_MESSAGE;
use super::{AnalysisRecord, DiscoveryScope, Engine, Outcome, Pass, PassStatus, ReviewScope};

/// A pass and its part of the outcome.
pub(super) type Task<'a, T> = LocalBoxFuture<'a, (Outcome, T)>;

/// Accepted invariant obligations and repository preferences matched to a batch's units.
#[derive(Clone, Default)]
pub(super) struct BatchRules<'a> {
    pub obligations: Vec<&'a PlannedObligation>,
    pub preferences: Vec<&'a PlannedPreference>,
}

impl<'a> BatchRules<'a> {
    pub fn for_obligation(obligation: &'a PlannedObligation) -> Self {
        Self {
            obligations: vec![obligation],
            preferences: Vec::new(),
        }
    }

    pub fn obligation_ids(&self) -> Vec<ObligationId> {
        self.obligations.iter().map(|o| o.obligation.id).collect()
    }

    pub fn preference_ids(&self) -> Vec<&'a str> {
        self.preferences
            .iter()
            .map(|p| p.rule_id.as_str())
            .collect()
    }

    pub fn all_rule_ids(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .obligations
            .iter()
            .map(|o| o.obligation.rule_id.clone())
            .chain(self.preferences.iter().map(|p| p.rule_id.clone()))
            .collect();
        out.sort();
        out.dedup();
        out
    }
}

/// A discovery batch that assesses obligations it shows whole: its context, the rules
/// linked to it and the indices of those obligations it assesses.
pub(super) type Combined<'a> = (&'a Vec<usize>, Context, BatchRules<'a>, Vec<usize>);

/// A discovery batch that also assessed obligations, waiting for verification.
pub(super) type Reviewed<'a> = (&'a Vec<usize>, BatchRules<'a>, Context, Option<Discovered>);

/// A chunk of the bounded error-contract pass waiting for stage-2 verification.
pub(super) type ErrorContractChunk<'a> = (usize, BatchRules<'a>, Context, Discovered);

/// Result of one stage-1 assessment task: a standalone assessment, a combined review whose
/// obligations fall back to standalone assessments when cut short, or the bounded error-contract
/// pass whose chunks carry any candidates to verify in stage 2.
pub(super) enum Assessing<'a> {
    Standalone,
    Review(Box<Reviewed<'a>>, Vec<&'a PlannedObligation>),
    ErrorContract(Vec<ErrorContractChunk<'a>>),
}

impl<P: ModelProvider, L: Ledger> Engine<'_, P, L> {
    /// An empty outcome for one pass.
    pub(super) fn part(&self) -> Outcome {
        Outcome {
            assessments: Vec::new(),
            candidates: Vec::new(),
            findings: Vec::new(),
            record: AnalysisRecord {
                schema_version: SchemaVersion,
                plan: self.router.plan.clone(),
                routes: Vec::new(),
                passes: Vec::new(),
                assessments: Vec::new(),
                discovered: Vec::new(),
                answers: Vec::new(),
                candidates: Vec::new(),
                attempts: Vec::new(),
                hops: Vec::new(),
            },
            limit_reached: false,
            gaps: Vec::new(),
            questions: Vec::new(),
            extra_evidence: Vec::new(),
            extra_decisions: Vec::new(),
            extra_comparisons: Vec::new(),
            requirements_check: None,
        }
    }

    /// Runs `tasks` at most `parallel` at a time, results in task order; tasks start in order,
    /// so earlier ones still reserve the budget first.
    pub(super) async fn each<T>(&self, tasks: Vec<Task<'_, T>>) -> Vec<(Outcome, T)> {
        in_order(tasks, self.parallel).await
    }

    pub(super) fn prior_suggestions_for(
        &self,
        batch: &[usize],
        rules: &BatchRules<'_>,
    ) -> Vec<(String, &PriorFindingSummary)> {
        if self.prior_revision.is_empty() {
            return Vec::new();
        }

        let (paths, rule_ids) = self.batch_paths_and_rules(batch, rules);
        matched_prior_suggestions(self.prior_revision, &paths, &rule_ids)
    }

    pub(super) fn with_prior(
        &self,
        prompt: Prompt,
        batch: &[usize],
        rules: &BatchRules<'_>,
        role: HistoryRole,
    ) -> Prompt {
        if self.prior_revision.is_empty() {
            return prompt;
        }

        let (paths, rule_ids) = self.batch_paths_and_rules(batch, rules);
        with_prior_revision(prompt, self.prior_revision, &paths, &rule_ids, role)
    }

    fn batch_paths_and_rules<'a>(
        &'a self,
        batch: &[usize],
        rules: &'a BatchRules<'a>,
    ) -> (Vec<&'a str>, Vec<&'a str>) {
        let mut paths: Vec<&str> = Vec::new();
        for &i in batch {
            for fragment in &self.packets[i].fragments {
                let p = fragment.code_ref.path.as_str();
                if !paths.contains(&p) {
                    paths.push(p);
                }
            }
            for unit_id in &self.packets[i].request.review_unit_ids {
                if let Some(unit) = self.plan.scope.units.iter().find(|u| u.id == *unit_id) {
                    for path in &unit.paths {
                        let p = path.as_str();
                        if !paths.contains(&p) {
                            paths.push(p);
                        }
                    }
                }
            }
        }
        let rule_ids: Vec<&str> = rules
            .obligations
            .iter()
            .map(|o| o.obligation.rule_id.as_str())
            .chain(rules.preferences.iter().map(|p| p.rule_id.as_str()))
            .collect();
        (paths, rule_ids)
    }

    pub(super) fn title(&self, batch: &[usize]) -> String {
        let mut questions: Vec<&str> = batch
            .iter()
            .map(|&i| self.packets[i].request.question.as_str())
            .collect();
        // The chunks of one unit ask the same question.
        questions.dedup();
        questions.join("\n")
    }

    /// Whether every span of the obligation's verification packet lies inside the batch's
    /// spans, with no required span left over the budget.
    pub(super) fn shown_whole(&self, obligation: ObligationId, batch: &[usize]) -> bool {
        let chunks: Vec<&EvidencePacket> = self
            .verification_packets(obligation)
            .map(|i| &self.packets[i])
            .collect();
        let shown: Vec<&CodeRef> = batch
            .iter()
            .flat_map(|&i| &self.packets[i].fragments)
            .map(|f| &f.code_ref)
            .collect();
        let inside = |r: &CodeRef| {
            shown.iter().any(|s| {
                s.side == r.side
                    && s.path == r.path
                    && s.blob_oid == r.blob_oid
                    && s.start_line <= r.start_line
                    && r.end_line <= s.end_line
            })
        };
        !chunks.is_empty()
            && chunks.iter().all(|packet| {
                packet
                    .excluded
                    .iter()
                    .all(|e| e.reason != REQUIRED_OVER_BUDGET)
                    && packet.fragments.iter().all(|f| inside(&f.code_ref))
            })
    }

    /// Whether `packet` carries at least one prompt-evaluated rule when discovery is restricted
    /// to prompt rules (`profiles: [project_rules]`).
    pub(super) fn packet_searchable(&self, packet: &EvidencePacket) -> bool {
        match self.discovery_scope {
            DiscoveryScope::AllUnits => true,
            DiscoveryScope::PromptRulesOnly => packet.request.review_unit_ids.iter().any(|u| {
                self.plan
                    .obligations
                    .iter()
                    .any(|o| o.check.is_none() && o.obligation.review_unit_ids.contains(u))
                    || self
                        .plan
                        .preferences
                        .iter()
                        .any(|p| p.check.is_none() && p.review_unit_ids.contains(u))
            }),
        }
    }

    /// Consecutive discovery packets whose shown tokens and number fit one request: one call
    /// for a small PR instead of one per review unit.
    pub(super) fn discovery_batches(&self) -> Vec<Vec<usize>> {
        let mut batches: Vec<(Vec<usize>, u32)> = Vec::new();
        for (i, packet) in self.packets.iter().enumerate() {
            if packet.request.obligation_id.is_some() || !self.packet_searchable(packet) {
                continue;
            }

            let tokens = packet.usage.tokens;
            match batches.last_mut() {
                Some((batch, used))
                    if batch.len() < self.batch_units && *used + tokens <= self.batch_tokens =>
                {
                    batch.push(i);
                    *used += tokens;
                }
                _ => batches.push((vec![i], tokens)),
            }
        }
        batches.into_iter().map(|(batch, _)| batch).collect()
    }

    /// The packet of an obligation, or its chunks when its required spans did not fit one.
    pub(super) fn verification_packets(
        &self,
        obligation: ObligationId,
    ) -> impl Iterator<Item = usize> {
        (0..self.packets.len())
            .filter(move |&i| self.packets[i].request.obligation_id == Some(obligation))
    }

    fn add_change_context(
        &self,
        context: &mut Context,
        about_tests: bool,
        unit_paths: &[RepoPath],
    ) {
        if self.review_scope != ReviewScope::Change {
            return;
        }

        context.add_changes(&self.snap.manifest);
        context.add_moves(&self.snap.manifest, self.snap);
        if let Some(dc) = &self.facts.deploy_context {
            add_deploy_context(context, dc, unit_paths);
        }

        if !self.facts.ci_checks.is_empty() {
            add_ci_checks(context, &self.facts.ci_checks);
        }

        if about_tests {
            context.add_test_removals(&self.snap.manifest, self.snap);
        }
    }

    fn unit_paths_for(&self, unit_ids: &[ReviewUnitId]) -> Vec<RepoPath> {
        let mut paths = Vec::new();
        for unit_id in unit_ids {
            if let Some(unit) = self.plan.scope.units.iter().find(|u| u.id == *unit_id) {
                for p in &unit.paths {
                    if !paths.contains(p) {
                        paths.push(p.clone());
                    }
                }
            }
        }
        paths
    }

    pub(super) fn context(&self, index: usize) -> Context {
        let mut context = Context::new(self.language);
        context.add_packet(
            &self.packets[index],
            &self.packet_evidence[index],
            self.snap,
        );
        let obligation = self.packets[index].request.obligation_id;
        let about_tests = self
            .plan
            .obligations
            .iter()
            .any(|o| Some(o.obligation.id) == obligation && o.about_tests);
        let unit_paths = self.unit_paths_for(&self.packets[index].request.review_unit_ids);
        self.add_change_context(&mut context, about_tests, &unit_paths);
        context
    }

    /// The spans of a discovery batch and the obligations and preferences linked to its units.
    pub(super) fn batch_view(&self, batch: &[usize]) -> (Context, BatchRules<'_>) {
        let mut context = Context::new(self.language);
        for &i in batch {
            context.add_packet(&self.packets[i], &self.packet_evidence[i], self.snap);
        }

        let units: Vec<ReviewUnitId> = batch
            .iter()
            .flat_map(|&i| self.packets[i].request.review_unit_ids.iter().copied())
            .collect();
        let obligations = self
            .plan
            .obligations
            .iter()
            .filter(|o| {
                o.check.is_none()
                    && o.obligation
                        .review_unit_ids
                        .iter()
                        .any(|u| units.contains(u))
            })
            .collect::<Vec<&PlannedObligation>>();
        let preferences = self
            .plan
            .preferences
            .iter()
            .filter(|p| p.check.is_none() && p.review_unit_ids.iter().any(|u| units.contains(u)))
            .collect::<Vec<&PlannedPreference>>();
        let about_tests = obligations.iter().any(|o| o.about_tests);
        let unit_paths = self.unit_paths_for(&units);
        self.add_change_context(&mut context, about_tests, &unit_paths);

        (
            context,
            BatchRules {
                obligations,
                preferences,
            },
        )
    }
}

/// Records validated discovery; open questions and candidates over the cap reach the result.
pub(super) fn note(found: &Discovered, out: &mut Outcome) {
    let overflow = found
        .rejected
        .iter()
        .filter(|r| r.problems.iter().any(|p| p.starts_with(CANDIDATE_OVERFLOW)))
        .count();
    if overflow > 0 {
        out.limit_reached = true;
        out.gaps.push(format!(
            "{CANDIDATE_OVERFLOW}: {overflow} candidates over the cap were dropped"
        ));
    }

    out.questions.extend(
        found
            .unresolved_questions
            .iter()
            .map(|q| format!("open question: {q}")),
    );
    out.record.discovered.push(found.clone());
}

/// Records the pass and its attempts.
pub(super) fn record<T>(
    out: &mut Outcome,
    template: &str,
    packets: &[usize],
    obligation: Option<ObligationId>,
    rule_ids: Vec<String>,
    outcome: &RoutedOutcome<T>,
) {
    out.record.attempts.extend(outcome.attempts.iter().cloned());
    out.record.hops.extend(outcome.hops.iter().cloned());
    let status = match &outcome.value {
        Ok(_) => PassStatus::Done,
        Err(failure) => {
            out.limit_reached |= failure.quota_exhausted()
                || matches!(failure, TaskFailure::Budget { .. } | TaskFailure::Truncated);
            // The router already tried every eligible route, so a failed pass is final.
            let gap = if failure.quota_exhausted() {
                format!("{MODEL_QUOTA_EXHAUSTED}: {QUOTA_MESSAGE}")
            } else {
                format!("{template} pass on packets {packets:?} did not complete: {failure:?}")
            };
            if !out.gaps.contains(&gap) {
                out.gaps.push(gap);
            }

            PassStatus::Failed {
                failure: failure.clone(),
            }
        }
    };
    out.record.passes.push(Pass {
        template: template.to_owned(),
        packets: packets.to_vec(),
        obligation_id: obligation,
        rule_ids,
        status,
        attempt_ids: outcome.attempts.iter().map(|a| a.attempt_id).collect(),
        reused_from: outcome.reused_from,
        saved: outcome.saved,
        checkpoint_error: outcome.unkept.clone(),
    });
}

/// A task that finishes frees its slot at once, not when every earlier one has: a slow first
/// call no longer idles the rest. A later task may so reserve an attempt before a slow earlier
/// one's repair or next chunk does, which only matters under a tight attempt cap.
async fn in_order<F: Future>(tasks: Vec<F>, parallel: usize) -> Vec<F::Output> {
    let mut done: Vec<(usize, F::Output)> = stream::iter(tasks.into_iter().enumerate())
        .map(|(i, task)| async move { (i, task.await) })
        .buffer_unordered(parallel.max(1))
        .collect()
        .await;
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, output)| output).collect()
}

impl Outcome {
    /// Appends a pass cut short that is done again over smaller batches: its calls stay
    /// accounted, its gaps and unfinished assessments do not.
    pub(super) fn absorb_cut(&mut self, part: Outcome) {
        let (r, p) = (&mut self.record, part.record);
        r.passes.extend(p.passes.into_iter().map(|mut pass| {
            if let PassStatus::Failed { failure } = pass.status {
                pass.status = PassStatus::Split { failure };
            }

            pass
        }));
        r.attempts.extend(p.attempts);
        r.hops.extend(p.hops);
    }

    /// Appends one pass's part; same-location findings are merged at the end, most severe kept.
    pub(super) fn absorb(&mut self, part: Outcome) {
        self.assessments.extend(part.assessments);
        self.candidates.extend(part.candidates);
        self.findings.extend(part.findings);
        let (r, p) = (&mut self.record, part.record);
        r.passes.extend(p.passes);
        r.assessments.extend(p.assessments);
        r.discovered.extend(p.discovered);
        r.answers.extend(p.answers);
        r.attempts.extend(p.attempts);
        r.hops.extend(p.hops);
        self.limit_reached |= part.limit_reached;
        for gap in part.gaps {
            if !self.gaps.contains(&gap) {
                self.gaps.push(gap);
            }
        }

        self.questions.extend(part.questions);
        for ev in part.extra_evidence {
            if !self.extra_evidence.iter().any(|e| e.id == ev.id) {
                self.extra_evidence.push(ev);
            }
        }
        if part.requirements_check.is_some() {
            self.requirements_check = part.requirements_check;
        }

        self.extra_decisions.extend(part.extra_decisions);
        self.extra_comparisons.extend(part.extra_comparisons);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::FutureExt;
    use tokio::sync::oneshot;
    use tokio::time::timeout;

    use super::in_order;

    #[tokio::test]
    async fn a_finished_task_frees_its_slot_while_an_earlier_one_still_runs() {
        let (send, wait) = oneshot::channel::<()>();
        // The first task finishes only after the third has started, which needs the slot
        // the second frees while the first still runs.
        let tasks = vec![
            async move { wait.await.map_or(9, |()| 0) }.boxed_local(),
            async { 1 }.boxed_local(),
            async move {
                let _ = send.send(());
                2
            }
            .boxed_local(),
        ];
        let done = timeout(Duration::from_secs(5), in_order(tasks, 2))
            .await
            .expect("a free slot starts the next task");
        assert_eq!(done, [0, 1, 2]);
    }
}
