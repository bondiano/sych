//! Evaluation-stage replay resolution and per-run discovery/attempt statistics helpers.

use std::collections::BTreeMap;

use sych_adapters::git::LocalSnapshot;
use sych_core::analysis::Discovered;
use sych_core::broker::EvidencePacket;
use sych_core::eval_quality::VerificationStageCase;
use sych_core::model::AttemptRecord;
use sych_core::{
    Candidate, CandidateId, CandidateOrigin, CandidateProvenance, CodeRef, VerificationStatus,
    derived_uuid,
};

use super::outcome::ModelAnalysis;
use crate::backend::Routing;

/// Resolves a versioned [`VerificationStageCase`] against this case's pinned [`LocalSnapshot`]
/// and built [`EvidencePacket`]s so the production verifier evaluates the exact fixed candidates
/// against the case's own evidence with zero discovery calls.
pub(super) fn resolve_stage_verification_case(
    snap: &LocalSnapshot,
    packets: &[EvidencePacket],
    stage_case: &VerificationStageCase,
) -> anyhow::Result<Vec<Discovered>> {
    if packets.is_empty() {
        anyhow::bail!(
            "case `{}` has no context packets to replay verification candidates",
            stage_case.case_id
        );
    }

    let mut by_batch: BTreeMap<Vec<usize>, Vec<Candidate>> = BTreeMap::new();
    for (idx, sym) in stage_case.candidates.iter().enumerate() {
        let mut anchors: Vec<CodeRef> = Vec::with_capacity(sym.anchors.len());
        for loc in &sym.anchors {
            let code_ref = snap
                .code_ref(loc.side, &loc.path, loc.start_line, loc.end_line)
                .map_err(|e| {
                    anyhow::anyhow!(
                        "case `{}` candidate `{}` anchor `{}:{}-{}`: {e}",
                        stage_case.case_id,
                        sym.id,
                        loc.path,
                        loc.start_line,
                        loc.end_line
                    )
                })?;
            anchors.push(code_ref);
        }

        let mut batch: Vec<usize> = packets
            .iter()
            .enumerate()
            .filter_map(|(pi, packet)| {
                let touches = packet.fragments.iter().any(|frag| {
                    anchors
                        .iter()
                        .any(|anchor| frag.code_ref.path == anchor.path)
                });
                touches.then_some(pi)
            })
            .collect();
        if batch.is_empty() {
            batch.push(0);
        }

        let provenance = sym.provenance_slot.map(|slot| CandidateProvenance {
            slot,
            profile: sym
                .provenance_profile
                .clone()
                .unwrap_or_else(|| "stage-input".into()),
            model: sym.provenance_model.clone(),
            attempt_id: None,
        });
        let candidate = Candidate {
            id: CandidateId(derived_uuid(&[
                "stage_verification",
                &stage_case.case_id,
                &sym.id,
                &idx.to_string(),
            ])),
            origin: CandidateOrigin::Model,
            category: sym.category,
            proposed_severity: sym.proposed_severity,
            claim: sym.claim.clone(),
            causal_chain: sym.causal_chain.clone(),
            anchors,
            consequences: if sym.consequence.is_empty() {
                Vec::new()
            } else {
                vec![sym.consequence.clone()]
            },
            conditions: sym.conditions.clone(),
            refutation: sym.disproof_question.clone(),
            evidence_ids: Vec::new(),
            obligation_ids: Vec::new(),
            preference_ids: Vec::new(),
            verification_status: VerificationStatus::Pending,
            limitations: Vec::new(),
            verdicts: Vec::new(),
            provenance,
            cluster_id: None,
            supporters: Vec::new(),
            pre_filter: None,
            invariant: None,
        };
        by_batch.entry(batch).or_default().push(candidate);
    }

    Ok(by_batch
        .into_iter()
        .map(|(batch, candidates)| Discovered {
            batch,
            candidates,
            ..Discovered::default()
        })
        .collect())
}

pub(super) fn collect_eval_stats(
    analysis: Option<&ModelAnalysis>,
    replay: Option<&[Discovered]>,
    model: Option<&Routing>,
) -> (Vec<Discovered>, Vec<usize>, usize, Vec<AttemptRecord>) {
    // Only general searches count: a risk audit looks for its rule alone. A replay searches
    // nothing, so the packets its frozen discoveries searched stand in.
    let discovered: Vec<Discovered> = analysis
        .iter()
        .flat_map(|a| a.outcome.record.discovered.iter().cloned())
        .chain(replay.unwrap_or_default().iter().cloned())
        .collect();
    let mut searched: Vec<usize> = discovered
        .iter()
        .filter(|d| d.audit.is_none())
        .flat_map(|d| d.batch.iter().copied())
        .collect();
    searched.sort_unstable();
    searched.dedup();
    let configured_slots = model.map_or(1, |m| m.plan.reviewer_panel.len().max(1));
    let discovered_slots = discovered
        .iter()
        .filter(|d| d.audit.is_none())
        .filter_map(|d| d.slot)
        .map(|s| usize::try_from(s).unwrap_or(0) + 1)
        .max()
        .unwrap_or(1);
    let panel_size = configured_slots.max(discovered_slots);
    let attempts = analysis
        .map(|a| a.outcome.record.attempts.clone())
        .unwrap_or_default();
    (discovered, searched, panel_size, attempts)
}
