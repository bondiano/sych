//! Bounded two-round task requirements verification pass (`#363`).
//!
//! Runs strictly when `--requirements-file` was provided. Round 1 (`requirements@1`) assesses
//! every parsed criterion against the change's `HEAD` spans and evidence, optionally emitting
//! up to 4 typed broker `ContextAsk`s (e.g. to inspect unchanged `HEAD` helpers). If valid asks
//! add new spans and criteria remain inconclusive, at most one follow-up round
//! (`requirements_followup@1`) re-evaluates only those inconclusive criteria. Every citation is
//! deterministically validated and ungrounded claims are downgraded to `CHECK_MANUALLY`.

use std::collections::BTreeSet;
use std::mem;

use sych_core::analysis::{Context, add_ci_checks, context_asks};
use sych_core::broker::PacketResolution;
use sych_core::config::Role;
use sych_core::model::{Ledger, ModelProvider, TaskFailure};
use sych_core::requirements::{
    REQUIREMENTS_FOLLOWUP, REQUIREMENTS_PASS, REQUIREMENTS_SCHEMA, RequirementCriterion,
    RequirementStatus, RequirementsDocument, RequirementsDraft, ValidationFlags,
    merge_followup_draft, requirements_followup_prompt, requirements_prompt,
    validate_requirements_draft,
};

use super::parts::record;
use super::{Engine, Outcome};

impl<P: ModelProvider, L: Ledger> Engine<'_, P, L> {
    /// Evaluates `self.requirements` when present and attaches a validated advisory
    /// `RequirementsReport` onto `out.requirements_check`. Never touches `out.findings`,
    /// `out.assessments`, or policy blocking.
    pub(super) async fn run_requirements_check(&self, out: &mut Outcome) {
        let Some(doc) = self.requirements else {
            return;
        };

        let (mut context, packet_indices, mut flags) = self.build_requirements_context(out);
        let prompt = requirements_prompt(doc, &context);
        let outcome = self
            .router
            .leaving::<RequirementsDraft>(Role::Reviewer, &prompt, REQUIREMENTS_SCHEMA, 0)
            .await;
        record(
            out,
            REQUIREMENTS_PASS,
            &packet_indices,
            None,
            Vec::new(),
            &outcome,
        );

        let mut round1 = match outcome.value {
            Ok(draft) => draft,
            Err(failure) => {
                note_failure(&failure, &mut flags);
                out.requirements_check = Some(validate_requirements_draft(
                    doc,
                    None,
                    &context,
                    self.snap,
                    &flags,
                    self.redactor,
                ));
                return;
            }
        };

        let raw_asks = mem::take(&mut round1.context_requests);
        let (valid_asks, rejected_asks) = context_asks(raw_asks);
        for rejected in rejected_asks {
            flags
                .gaps
                .push(format!("requirements ask rejected: {rejected}"));
        }

        let inconclusive = inconclusive_criteria(doc, &round1);
        if !valid_asks.is_empty() && !inconclusive.is_empty() {
            let before_spans = context.spans();
            let before_blocks = context.blocks.len();
            self.answer(0, &valid_asks, &mut context, out);
            if context.spans() > before_spans || context.blocks.len() > before_blocks {
                let followup = requirements_followup_prompt(doc, &inconclusive, &context);
                let outcome2 = self
                    .router
                    .leaving::<RequirementsDraft>(Role::Reviewer, &followup, REQUIREMENTS_SCHEMA, 0)
                    .await;
                record(
                    out,
                    REQUIREMENTS_FOLLOWUP,
                    &packet_indices,
                    None,
                    Vec::new(),
                    &outcome2,
                );
                match outcome2.value {
                    Ok(draft2) => {
                        round1 = merge_followup_draft(round1, draft2);
                    }
                    Err(failure) => {
                        note_failure(&failure, &mut flags);
                    }
                }
            }
        }

        out.requirements_check = Some(validate_requirements_draft(
            doc,
            Some(round1),
            &context,
            self.snap,
            &flags,
            self.redactor,
        ));
    }

    fn build_requirements_context(&self, out: &Outcome) -> (Context, Vec<usize>, ValidationFlags) {
        let mut context = Context::new(self.language);
        let mut flags = ValidationFlags::default();

        // Prefer unit-level discovery packets so every changed file appears once without
        // duplicating per-obligation chunks.
        let mut selected: Vec<usize> = self
            .packets
            .iter()
            .enumerate()
            .filter(|(_, p)| p.request.obligation_id.is_none())
            .map(|(i, _)| i)
            .collect();
        if selected.is_empty() {
            selected = (0..self.packets.len()).collect();
        }

        let mut used_tokens: u32 = 0;
        let mut included = Vec::new();
        for i in selected {
            let packet = &self.packets[i];
            if !included.is_empty()
                && used_tokens.saturating_add(packet.usage.tokens) > self.batch_tokens
            {
                flags.context_truncated = true;
                flags.gaps.push(
                    "requirements context omitted additional packets to stay within the request token budget"
                        .into(),
                );
                break;
            }

            if packet.resolution != PacketResolution::Satisfied
                || !packet.excluded.is_empty()
                || !packet.gaps.is_empty()
            {
                flags.context_truncated = true;
            }

            context.add_packet(packet, &self.packet_evidence[i], self.snap);
            used_tokens = used_tokens.saturating_add(packet.usage.tokens);
            included.push(i);
        }

        if !self.plan.unreviewed.is_empty() || !self.plan.scope.excluded.is_empty() {
            flags.context_truncated = true;
        }

        if !context.limitations.is_empty() {
            flags.context_truncated = true;
        }

        context.add_changes(&self.snap.manifest);
        if !self.facts.ci_checks.is_empty() {
            add_ci_checks(&mut context, &self.facts.ci_checks);
        }

        let all_evidence: Vec<_> = self
            .evidence
            .iter()
            .chain(&out.extra_evidence)
            .cloned()
            .collect();
        for decision in self
            .facts
            .runtime_decisions
            .iter()
            .chain(&out.extra_decisions)
        {
            context.add_runtime_decision_evidence(decision, &all_evidence);
        }

        (context, included, flags)
    }
}

fn inconclusive_criteria(
    doc: &RequirementsDocument,
    draft: &RequirementsDraft,
) -> Vec<RequirementCriterion> {
    let met_ids: BTreeSet<&str> = draft
        .items
        .iter()
        .filter(|item| item.status == RequirementStatus::Met)
        .map(|item| item.criterion_id.as_str())
        .collect();
    doc.criteria
        .iter()
        .filter(|c| !met_ids.contains(c.id.as_str()))
        .cloned()
        .collect()
}

fn note_failure(failure: &TaskFailure, flags: &mut ValidationFlags) {
    match failure {
        TaskFailure::Budget { denied } => {
            flags.budget_exhausted = true;
            flags.gaps.push(format!(
                "requirements check stopped by run budget: {denied:?}"
            ));
        }
        other if other.quota_exhausted() => {
            flags.budget_exhausted = true;
            flags
                .gaps
                .push("requirements check stopped by provider model quota".into());
        }
        other => {
            flags.model_unavailable = true;
            flags
                .gaps
                .push(format!("requirements check model call failed: {other:?}"));
        }
    }
}
