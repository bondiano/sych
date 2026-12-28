//! Model analysis without I/O: what each role is shown, the contract it answers in
//! and the checks that turn its answer into candidates, assessments and findings. Model text
//! never sets a final status by itself; the reducer still decides the result.

mod aggregation;
mod assess;
pub mod ci;
mod context;
pub mod deploy_context;
mod discovery;
pub mod error_contract;
pub mod expansion;
pub mod followup;
pub mod history;
pub mod intent;
pub mod invariants;
mod prompt_rules;
pub mod prompts;
mod search_context;
pub mod tour_prompt;
mod verify;

pub use aggregation::{
    CLUSTER_LINE_WINDOW, CandidateCluster, cluster_candidates, filter_by_votes, merge_provenance,
};
pub use assess::{
    AssessmentOutput, AssessmentRecord, CriterionRecord, CriterionResult, CriterionStatus,
    ProposedStatus, not_assessed, unknown, unseen_violation, validate as validate_assessment,
};
pub use ci::add_ci_checks;
pub use context::{Anchor, Context, Move, Moves, moves, packet_evidence};
pub use deploy_context::add_deploy_context;
pub use discovery::{
    Answered, AskOperation, CANDIDATE_OVERFLOW, CandidateDraft, ContextAsk, Discovered,
    DiscoveryOutput, MAX_CONTEXT_ASKS, RejectedDraft, ReviewOutput, context_asks,
    drop_fixture_claims, effect_asks, obligation_id, preference_id, refuting_asks,
    validate as validate_discovery,
};
pub use error_contract::ErrorContractOutput;
pub use history::{
    DismissedFindingSummary, HistoryRole, PriorFindingSummary, PriorRevisionContext,
    matched_prior_suggestions, with_prior_revision,
};
pub use invariants::{
    BusinessInvariantOutput, InvariantCandidateDraft, add_invariants,
    validate as validate_invariants,
};
pub use verify::{
    CandidateVerdict, KnownDiagnostics, ObligationRules, ProposedChange, Verdict, Verified,
    VerifyInputs, VerifyOutput, merge_overlapping, validate as validate_verdicts,
    validate_with_prior as validate_verdicts_with_prior,
};

/// Model-written list items as the engine keeps them: trimmed, without empty ones, each once.
/// An empty open question or `needs:` must never reach a summary.
fn texts(items: Vec<String>) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for item in items {
        let item = item.trim();
        if !item.is_empty() && !kept.iter().any(|k| k == item) {
            kept.push(item.to_owned());
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    #[test]
    fn blank_and_repeated_items_are_dropped() {
        let items = ["", "  ", " q ", "q", "r"].map(String::from).into();
        assert_eq!(super::texts(items), ["q", "r"]);
    }
}
