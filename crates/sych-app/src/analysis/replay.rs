//! The verifier alone, over candidates frozen from an earlier run of the same snapshot: an old
//! and a new verifier judge identical candidates, whatever discovery would find this time.

use sych_core::VerificationStatus;
use sych_core::analysis::{AskOperation, Discovered, merge_overlapping};
use sych_core::model::{Ledger, ModelProvider};

use super::parts::BatchRules;
use super::{Engine, Outcome};

impl<P: ModelProvider, L: Ledger> Engine<'_, P, L> {
    /// Verifies each frozen discovery on the context its pass built: the batch view, or the
    /// audited obligation's packet, with the discovery's own context asks answered again.
    /// Multi-slot discoveries of the same batch are re-grouped and run through the configured
    /// aggregation mode while preserving each candidate's pre-filter provenance.
    /// Nothing is assessed, so only candidates and findings mean anything in the result.
    pub async fn replay(&self, frozen: Vec<Discovered>) -> Outcome {
        let mut out = self.part();
        out.record.routes = self.routes();

        let mut grouped_batches: Vec<(Vec<usize>, Vec<Discovered>)> = Vec::new();
        let mut audits: Vec<Discovered> = Vec::new();
        for mut found in frozen {
            // A record written before discoveries named their packets cannot be rebuilt.
            if found.batch.is_empty() {
                continue;
            }

            for candidate in &mut found.candidates {
                candidate.verification_status = VerificationStatus::Pending;
                candidate.limitations.clear();
                candidate.verdicts.clear();
                candidate.cluster_id = None;
                candidate.supporters.clear();
                candidate.pre_filter = None;
            }
            if found.audit.is_some() {
                audits.push(found);
            } else if let Some((_, group)) =
                grouped_batches.iter_mut().find(|(b, _)| *b == found.batch)
            {
                group.push(found);
            } else {
                let batch = found.batch.clone();
                grouped_batches.push((batch, vec![found]));
            }
        }

        for found in audits {
            let first = found.batch[0];
            let batch = found.batch.clone();
            let id = found.audit.expect("audit group");
            let mut context = self.context(first);
            let rules = BatchRules {
                obligations: self
                    .plan
                    .obligations
                    .iter()
                    .filter(|o| o.obligation.id == id)
                    .collect(),
                preferences: Vec::new(),
            };
            self.answer(first, &found.asks, &mut context, &mut out);
            self.verify(&batch, &rules, context, Some(found), &mut out)
                .await;
        }

        for (batch, group) in grouped_batches {
            let first = batch[0];
            let (mut context, rules) = self.batch_view(&batch);
            let mut seen_ops: Vec<AskOperation> = Vec::new();
            let mut asks = Vec::new();
            for d in &group {
                for ask in &d.asks {
                    if !seen_ops.contains(&ask.operation) {
                        seen_ops.push(ask.operation.clone());
                        asks.push(ask.clone());
                    }
                }
            }
            self.answer(first, &asks, &mut context, &mut out);
            let multi_slot = group.len() > 1 || self.panel_active();
            let all_candidates: Vec<_> = group.into_iter().flat_map(|d| d.candidates).collect();
            if multi_slot {
                self.aggregate_and_verify(&batch, &rules, context, all_candidates, &mut out)
                    .await;
            } else {
                let merged = Discovered {
                    batch: batch.clone(),
                    candidates: all_candidates,
                    ..Discovered::default()
                };
                self.verify(&batch, &rules, context, Some(merged), &mut out)
                    .await;
            }
        }

        out.findings = merge_overlapping(out.findings);
        out.record.candidates.clone_from(&out.candidates);
        out
    }
}
