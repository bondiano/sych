//! Bounded business-invariant pass (`business_invariant@1`, schema `business_invariant_review`):
//! enforces per-pass attempt, spend, and wall-clock caps, preserves the default no-execution
//! boundary (`static_only`), supports opt-in isolated verification (`existing_tests` /
//! `focused_test`) through admin-approved Docker profiles, and verifies every candidate through
//! the blind `verify@11` verifier.

use std::time::Duration;

use sych_adapters::execution;
use sych_adapters::git::LocalSnapshot;
use sych_core::analysis::{
    BusinessInvariantOutput, Context, Discovered, HistoryRole, add_invariants, drop_fixture_claims,
    invariants as inv_prompt, validate_invariants,
};
use sych_core::config::Role;
use sych_core::invariants::{
    FocusedTestSpec, InvariantFacts, InvariantSettings, InvariantVerifyMode,
};
use sych_core::model::{AttemptRecord, Ledger, ModelProvider};
use sych_core::{
    Candidate, CiFacts, Evidence, RepoPath, SourceSide, Timestamp, VerificationStatus,
};

use super::parts::{note, record};
use super::{Engine, Outcome, ReviewScope};

struct PassBudget {
    max_attempts: u32,
    max_cost_micro_usd: Option<u64>,
    timeout_seconds: u32,
    deadline: Option<Timestamp>,
    attempts_used: u32,
    spent_micro_usd: u64,
}

impl PassBudget {
    fn new(settings: &InvariantSettings, run_deadline: Option<Timestamp>, now: Timestamp) -> Self {
        let timeout_seconds = settings.effective_timeout_seconds();
        let own = now
            .checked_add(Duration::from_secs(timeout_seconds.into()))
            .ok();
        let deadline = match (run_deadline, own) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        Self {
            max_attempts: settings.effective_max_attempts(),
            max_cost_micro_usd: Some(settings.effective_max_cost_micro_usd()),
            timeout_seconds,
            deadline,
            attempts_used: 0,
            spent_micro_usd: 0,
        }
    }

    fn record(&mut self, attempts: &[AttemptRecord]) {
        self.attempts_used = self
            .attempts_used
            .saturating_add(u32::try_from(attempts.len()).unwrap_or(u32::MAX));
        let delta: u64 = attempts
            .iter()
            .filter_map(|a| a.charge.or(a.reference))
            .map(|m| m.0)
            .fold(0, u64::saturating_add);
        self.spent_micro_usd = self.spent_micro_usd.saturating_add(delta);
    }

    fn check(&self, now: Timestamp) -> Option<String> {
        if self.attempts_used >= self.max_attempts {
            return Some(format!(
                "INVARIANT_LIMIT_REACHED: max_attempts ({}) reached for business-invariant pass",
                self.max_attempts
            ));
        }

        if let Some(cap) = self.max_cost_micro_usd
            && self.spent_micro_usd >= cap
        {
            return Some(format!(
                "INVARIANT_LIMIT_REACHED: max_cost_micro_usd ({cap}) reached \
                 (spent {} micro-USD) for business-invariant pass",
                self.spent_micro_usd
            ));
        }

        if let Some(deadline) = self.deadline
            && now >= deadline
        {
            return Some(format!(
                "INVARIANT_LIMIT_REACHED: timeout_seconds ({}) reached for business-invariant pass",
                self.timeout_seconds
            ));
        }

        None
    }
}

fn push_gap(gaps: &mut Vec<String>, gap: String) {
    if !gaps.contains(&gap) {
        gaps.push(gap);
    }
}

impl<P: ModelProvider, L: Ledger> Engine<'_, P, L> {
    /// Runs the bounded business-invariant pass on change reviews when source-backed invariant
    /// cases were collected. Respects explicit attempt, spend, and wall-clock caps without
    /// aborting earlier review passes.
    pub(super) async fn run_business_invariants(
        &self,
        batches: &[Vec<usize>],
        kept: u32,
        out: &mut Outcome,
    ) {
        if self.review_scope != ReviewScope::Change || !self.invariants.enabled {
            return;
        }

        let Some(inv_facts) = self
            .facts
            .invariants
            .as_deref()
            .filter(|f| !f.cases.is_empty())
        else {
            return;
        };

        let matching = self.invariant_batches(batches, inv_facts);
        if matching.is_empty() {
            return;
        }

        let mut budget =
            PassBudget::new(&self.invariants, self.router.deadline, (self.router.now)());
        for batch in matching {
            if let Some(limit_msg) = budget.check((self.router.now)()) {
                out.limit_reached = true;
                push_gap(&mut out.gaps, limit_msg);
                break;
            }

            let (mut context, rules) = self.batch_view(batch);
            let unit_paths = self.batch_unit_paths(batch);
            add_invariants(&mut context, inv_facts, &unit_paths, &self.invariants);
            self.attach_existing_isolated_ci(&mut context);

            let prompt = self.with_prior(
                inv_prompt::prompt(&context, &self.title(batch)),
                batch,
                &rules,
                HistoryRole::Reviewer,
            );
            let outcome = self
                .router
                .leaving_capped::<BusinessInvariantOutput>(
                    Role::Reviewer,
                    &prompt,
                    inv_prompt::SCHEMA_NAME,
                    kept,
                    budget.deadline,
                )
                .await;
            budget.record(&outcome.attempts);
            record(out, inv_prompt::TEMPLATE, batch, None, Vec::new(), &outcome);

            let Ok(output) = outcome.value else {
                continue;
            };
            let key = format!("{}:{batch:?}", inv_prompt::TEMPLATE);
            let found = Discovered {
                batch: batch.clone(),
                ..drop_fixture_claims(
                    validate_invariants(output, &key, &context, self.snap),
                    self.fixture_paths,
                )
            };
            note(&found, out);
            if !found.asks.is_empty() {
                self.answer(batch[0], &found.asks, &mut context, out);
            }

            if found.candidates.is_empty() {
                continue;
            }

            self.apply_invariant_verify_mode(&found.candidates, &mut context, &budget, out);

            if let Some(limit_msg) = budget.check((self.router.now)()) {
                out.limit_reached = true;
                push_gap(&mut out.gaps, limit_msg.clone());
                for mut candidate in found.candidates {
                    candidate.verification_status = VerificationStatus::Unresolved;
                    candidate.limitations.push(limit_msg.clone());
                    out.candidates.push(candidate);
                }
                break;
            }

            let before = out.record.attempts.len();
            self.verify_with_deadline(batch, &rules, context, Some(found), budget.deadline, out)
                .await;
            budget.record(&out.record.attempts[before..]);
        }
    }

    fn invariant_batches<'b>(
        &self,
        batches: &'b [Vec<usize>],
        inv_facts: &InvariantFacts,
    ) -> Vec<&'b Vec<usize>> {
        batches
            .iter()
            .filter(|batch| {
                let paths = self.batch_unit_paths(batch);
                inv_facts
                    .cases
                    .iter()
                    .any(|c| paths.iter().any(|p| c.touches(p)))
            })
            .collect()
    }

    fn batch_unit_paths(&self, batch: &[usize]) -> Vec<RepoPath> {
        let mut paths = Vec::new();
        for &idx in batch {
            for uid in &self.packets[idx].request.review_unit_ids {
                if let Some(unit) = self.plan.scope.units.iter().find(|u| u.id == *uid) {
                    for p in &unit.paths {
                        if !paths.contains(p) {
                            paths.push(p.clone());
                        }
                    }
                }
            }
        }
        paths
    }

    /// Attaches any already-executed head-bound isolated `CiFacts` (e.g. from `deep_verification`
    /// profiles or explicit `--check`) when verification mode opts out of `static_only`.
    fn attach_existing_isolated_ci(&self, context: &mut Context) {
        if self.invariants.verify_mode == InvariantVerifyMode::StaticOnly {
            return;
        }

        for ci in self
            .facts
            .ci
            .iter()
            .filter(|c| c.runner.is_some() && c.side != Some(SourceSide::DiffBase))
        {
            let id = ci.evidence_id();
            if let Some(ev) = self.evidence.iter().find(|e| e.id == id) {
                context.add_executed_test_evidence(ev, ci);
            }
        }
    }

    /// Enforces the verification boundary (`static_only` runs nothing; `existing_tests` and
    /// `focused_test` run an admin-approved isolated Docker profile ONLY when server execution
    /// is enabled, the head is not a fork, and the pass budget/timeout has not elapsed).
    fn apply_invariant_verify_mode(
        &self,
        candidates: &[Candidate],
        context: &mut Context,
        budget: &PassBudget,
        out: &mut Outcome,
    ) {
        match self.invariants.verify_mode {
            InvariantVerifyMode::StaticOnly => {}
            InvariantVerifyMode::ExistingTests => {
                let Some(profile) = self.invariants.verification_profile.as_deref() else {
                    return;
                };
                if let Some(spec) = existing_tests_spec(candidates) {
                    self.run_isolated_invariant_spec(profile, &spec, context, budget, out);
                }
            }
            InvariantVerifyMode::FocusedTest => {
                let Some(profile) = self.invariants.verification_profile.as_deref() else {
                    push_gap(
                        &mut out.gaps,
                        "INVARIANT_PROFILE_UNSET: invariants.verify_mode is focused_test but \
                         invariants.verification_profile is not configured"
                            .into(),
                    );
                    return;
                };
                for spec in focused_specs(candidates) {
                    if let Some(limit_msg) = budget.check((self.router.now)()) {
                        out.limit_reached = true;
                        push_gap(&mut out.gaps, limit_msg);
                        break;
                    }

                    self.run_isolated_invariant_spec(profile, &spec, context, budget, out);
                }
            }
        }
    }

    fn run_isolated_invariant_spec(
        &self,
        profile: &str,
        spec: &FocusedTestSpec,
        context: &mut Context,
        budget: &PassBudget,
        out: &mut Outcome,
    ) {
        if let Some(limit_msg) = budget.check((self.router.now)()) {
            out.limit_reached = true;
            push_gap(&mut out.gaps, limit_msg);
            return;
        }

        match execution::run_focused_invariant_check(
            self.snap,
            self.execution,
            self.fork.is_fork(),
            profile,
            spec,
        ) {
            Ok(Some(ci_facts)) => attach_new_isolated_evidence(
                self.snap,
                &ci_facts,
                (self.router.now)(),
                context,
                &mut out.extra_evidence,
            ),
            Ok(None) => {}
            Err(gap) => push_gap(&mut out.gaps, gap.to_string()),
        }
    }
}

fn attach_new_isolated_evidence(
    snap: &LocalSnapshot,
    ci_facts: &CiFacts,
    now: Timestamp,
    context: &mut Context,
    extra_evidence: &mut Vec<Evidence>,
) {
    if let Ok(ev) = ci_facts.to_evidence(&snap.snapshot, now) {
        context.add_executed_test_evidence(&ev, ci_facts);
        if !extra_evidence.iter().any(|e| e.id == ev.id) {
            extra_evidence.push(ev);
        }
    }
}

fn existing_tests_spec(candidates: &[Candidate]) -> Option<FocusedTestSpec> {
    let mut target_tests = Vec::new();
    let mut first_link = None;
    for candidate in candidates {
        if let Some(link) = &candidate.invariant {
            first_link.get_or_insert(link);
            for t in &link.existing_tests {
                if !target_tests.contains(t) {
                    target_tests.push(t.clone());
                }
            }
        }
    }
    let link = first_link?;
    (!target_tests.is_empty()).then(|| FocusedTestSpec {
        name: format!("existing_{}", link.domain.as_str()),
        domain: link.domain,
        invariant_statement: link.invariant_statement.clone(),
        setup: "run existing repository tests correlated with changed invariant".into(),
        action: format!("execute targeted tests: {}", target_tests.join(", ")),
        expected_events: vec!["existing_tests_pass_without_regression".into()],
        target_tests,
    })
}

fn focused_specs(candidates: &[Candidate]) -> Vec<FocusedTestSpec> {
    let mut specs = Vec::new();
    for candidate in candidates {
        let Some(link) = &candidate.invariant else {
            continue;
        };
        let spec = link
            .focused_test
            .clone()
            .unwrap_or_else(|| FocusedTestSpec {
                name: format!("focused_{}", link.domain.as_str()),
                domain: link.domain,
                invariant_statement: link.invariant_statement.clone(),
                setup: candidate.conditions.join("; "),
                action: link.observable_mismatch.clone(),
                expected_events: vec![link.invariant_statement.clone()],
                target_tests: link.existing_tests.clone(),
            });
        specs.push(spec);
        // Bound isolated focused test invocations per batch.
        if specs.len() >= 2 {
            break;
        }
    }
    specs
}
