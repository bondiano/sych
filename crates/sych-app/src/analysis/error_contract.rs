//! Bounded error-handling contract pass (`error_contract@1`, schema `error_contract_review`).
//! Assesses `ERROR-CONTRACT` with separate lint, CI and contract channels and emits candidates
//! for stage-2 verification only when regressions are proposed.

use sych_core::analysis::{
    Discovered, ErrorContractOutput, HistoryRole, drop_fixture_claims, error_contract,
    validate_assessment, validate_discovery,
};
use sych_core::broker::REQUIRED_OVER_BUDGET;
use sych_core::config::Role;
use sych_core::model::{Ledger, ModelProvider};
use sych_core::{PlannedObligation, RepoPath};

use super::parts::{BatchRules, ErrorContractChunk, note, record};
use super::passes::failed;
use super::redo::turned_away_pass;
use super::{Engine, Outcome, Pass, PassStatus};

impl<P: ModelProvider, L: Ledger> Engine<'_, P, L> {
    /// Bounded error-handling contract pass (`error_contract@1`): compares changed error handlers
    /// against BASE enclosing functions, docs and callers with lint/CI/contract channels kept
    /// strictly separate. Returns chunks with non-empty candidates for stage-2 verification.
    pub(super) async fn assess_error_contract<'a>(
        &self,
        planned: &'a PlannedObligation,
        kept: u32,
        out: &mut Outcome,
    ) -> Vec<ErrorContractChunk<'a>> {
        let id = planned.obligation.id;
        let chunks: Vec<usize> = self.verification_packets(id).collect();
        let mut to_verify = Vec::new();
        for index in chunks {
            let mut part = self.part();
            let found = self
                .assess_error_contract_chunk(planned, index, kept, &mut part)
                .await;
            if turned_away_pass(&part, &[error_contract::TEMPLATE]) && self.rested().await {
                out.absorb_cut(part);
                if let Some(chunk) = self
                    .assess_error_contract_chunk(planned, index, kept, out)
                    .await
                {
                    to_verify.push(chunk);
                }
            } else {
                out.absorb(part);
                if let Some(chunk) = found {
                    to_verify.push(chunk);
                }
            }
        }
        to_verify
    }

    async fn assess_error_contract_chunk<'a>(
        &self,
        planned: &'a PlannedObligation,
        index: usize,
        kept: u32,
        out: &mut Outcome,
    ) -> Option<ErrorContractChunk<'a>> {
        let id = planned.obligation.id;
        let packet = &self.packets[index];
        if packet
            .excluded
            .iter()
            .any(|e| e.reason == REQUIRED_OVER_BUDGET)
        {
            out.record.passes.push(Pass {
                template: error_contract::TEMPLATE.into(),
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
            return None;
        }

        let unit_paths: Vec<RepoPath> = packet
            .request
            .review_unit_ids
            .iter()
            .filter_map(|uid| self.plan.scope.units.iter().find(|u| u.id == *uid))
            .flat_map(|u| u.paths.iter().cloned())
            .collect();
        let fallback_tests = self
            .facts
            .error_contracts
            .as_ref()
            .map(|ec| ec.suggested_tests(&unit_paths))
            .unwrap_or_default();
        let mut context = self.context(index);
        if let Some(ec) = &self.facts.error_contracts {
            error_contract::add_channels(&mut context, ec, &unit_paths);
        }

        let rules = BatchRules::for_obligation(planned);
        let prompt = self.with_prior(
            error_contract::prompt(&context, planned),
            &[index],
            &rules,
            HistoryRole::Reviewer,
        );
        let outcome = self
            .router
            .leaving::<ErrorContractOutput>(Role::Reviewer, &prompt, "error_contract_review", kept)
            .await;
        record(
            out,
            error_contract::TEMPLATE,
            &[index],
            Some(id),
            vec![planned.obligation.rule_id.clone()],
            &outcome,
        );
        match outcome.value {
            Ok(output) => {
                let (assessment_out, discovery_out, model_tests) = output.split();
                let record = error_contract::enrich_unknown(
                    self.checked(validate_assessment(
                        assessment_out,
                        planned,
                        "ob-1",
                        &context,
                        self.snap,
                    )),
                    &model_tests,
                    &fallback_tests,
                );
                out.assessments.push(record.assessment.clone());
                out.record.assessments.push(record);
                let ids = rules.obligation_ids();
                let prefs = rules.preference_ids();
                let key = format!("{}:[{index}]", error_contract::TEMPLATE);
                let found = Discovered {
                    batch: vec![index],
                    audit: Some(id),
                    ..drop_fixture_claims(
                        validate_discovery(discovery_out, &key, &context, &ids, &prefs, self.snap),
                        self.fixture_paths,
                    )
                };
                note(&found, out);
                (!found.candidates.is_empty()).then_some((index, rules, context, found))
            }
            Err(failure) => {
                let record =
                    error_contract::enrich_unknown(failed(planned, &failure), &[], &fallback_tests);
                out.assessments.push(record.assessment.clone());
                out.record.assessments.push(record);
                None
            }
        }
    }
}
