//! Where the review lost a labelled defect it missed, and how much the totals vary between
//! runs of a nondeterministic model.

use serde::{Deserialize, Serialize};
use sych_core::broker::EvidencePacket;
use sych_core::eval_quality::{DefectAttribution, LossStage};
use sych_core::{
    CodeRef, ObligationStatus, PreFilterDisposition, ReviewResult, VerificationStatus,
};

use super::ExpectedFinding;
use super::score::{Remark, Totals, correctness, hits, overlaps};

/// Missed labelled defects by the furthest stage a correctness candidate reached; the buckets
/// add up to `expected_findings - matched_expected`.
#[derive(Serialize, Deserialize, Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Losses {
    /// No candidate reached the labelled lines, though a finished search was shown them: a model
    /// miss.
    pub(super) not_discovered: u32,
    /// No candidate reached the labelled lines and no packet showed them: the context lost them
    /// before any model could look.
    pub(super) not_shown: u32,
    /// No candidate reached the labelled lines, and every search shown them failed, was cut
    /// off or never ran: the provider or the deadline lost them, not the model.
    pub(super) discovery_failed: u32,
    /// Only candidates dropped by pre-filter voting reached them; verifier never saw them.
    #[serde(default)]
    pub(super) vote_filtered: u32,
    /// Only candidates the verifier rejected reached them.
    pub(super) verifier_rejected: u32,
    /// A candidate left unresolved or never verified reached them, and none was confirmed.
    pub(super) verifier_unresolved: u32,
    /// Lost during deduplication/merging (isolated deduplication stage).
    #[serde(default)]
    pub(super) dedup_lost: u32,
    /// A confirmed candidate reached them, yet no finding is at those lines: it was merged
    /// into an overlapping finding, or the verdict anchored it elsewhere.
    pub(super) confirmed_unmatched: u32,
}

impl Losses {
    pub(super) fn add(&mut self, other: &Self) {
        self.not_discovered += other.not_discovered;
        self.not_shown += other.not_shown;
        self.discovery_failed += other.discovery_failed;
        self.vote_filtered += other.vote_filtered;
        self.verifier_rejected += other.verifier_rejected;
        self.verifier_unresolved += other.verifier_unresolved;
        self.dedup_lost += other.dedup_lost;
        self.confirmed_unmatched += other.confirmed_unmatched;
    }
}

/// Labelled defects no correctness finding hit, preserving their index in `expected`.
pub(super) fn missed<'a>(
    expected: &[&'a ExpectedFinding],
    findings: &[&Remark<'_>],
) -> Vec<(usize, &'a ExpectedFinding)> {
    expected
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, e)| hits(&[e], findings) == 0)
        .collect()
}

/// Obligations left UNKNOWN because their required context did not fit a request.
pub(super) fn context_limited(result: &ReviewResult) -> usize {
    result
        .obligations
        .iter()
        .filter(|o| {
            matches!(&o.status, ObligationStatus::Unknown { reason_code, .. }
                if reason_code == "CONTEXT_LIMIT")
        })
        .count()
}

/// Code a run showed the model: in every packet, and in the packets a search that finished
/// was shown.
#[derive(Default)]
pub(super) struct Shown<'a> {
    pub(super) all: Vec<&'a CodeRef>,
    pub(super) searched: Vec<&'a CodeRef>,
}

impl<'a> Shown<'a> {
    /// `searched`: indexes into `packets`.
    pub(super) fn of(packets: &'a [EvidencePacket], searched: &[usize]) -> Self {
        let refs = |p: &'a EvidencePacket| p.fragments.iter().map(|f| &f.code_ref);
        Self {
            all: packets.iter().flat_map(refs).collect(),
            searched: searched
                .iter()
                .filter_map(|&i| packets.get(i))
                .flat_map(refs)
                .collect(),
        }
    }

    /// Whether any packet shows the labelled defect.
    fn shown(&self, label: &ExpectedFinding) -> bool {
        at(&self.all, label)
    }

    /// The labelled defect is shown in a packet, but in none a finished search was shown.
    fn unsearched(&self, label: &ExpectedFinding) -> bool {
        self.shown(label) && !at(&self.searched, label)
    }
}

fn at(refs: &[&CodeRef], label: &ExpectedFinding) -> bool {
    label
        .evidence_locations
        .iter()
        .any(|l| refs.iter().any(|r| overlaps(r, l)))
}

/// `missed`: labelled defects no correctness finding hit; `candidates`: every candidate of
/// the run with its verification status, empty without a verifier.
pub(super) fn attribute_losses(
    case_id: &str,
    missed: &[(usize, &ExpectedFinding)],
    candidates: &[Remark<'_>],
    shown: &Shown<'_>,
) -> (Losses, Vec<DefectAttribution>) {
    let mut out = Losses::default();
    let mut attributions = Vec::with_capacity(missed.len());
    for &(idx, label) in missed {
        let reached: Vec<&Remark<'_>> = candidates
            .iter()
            .filter(|c| correctness(c.category) && hits(&[label], &[c]) > 0)
            .collect();
        let (stage, detail) = if reached.is_empty() && !shown.shown(label) {
            out.not_shown += 1;
            (LossStage::NotShown, "labelled lines were not in any packet")
        } else if reached.is_empty() && shown.unsearched(label) {
            out.discovery_failed += 1;
            (
                LossStage::DiscoveryFailed,
                "labelled lines were shown, but no finished discovery searched them",
            )
        } else if reached.is_empty() {
            out.not_discovered += 1;
            (
                LossStage::NotDiscovered,
                "finished discovery saw the lines and proposed no candidate",
            )
        } else if reached
            .iter()
            .any(|c| c.status == VerificationStatus::Confirmed)
        {
            out.confirmed_unmatched += 1;
            (
                LossStage::ConfirmedUnmatched,
                "confirmed candidate reached the lines but no published finding matched",
            )
        } else if reached.iter().all(|c| {
            matches!(
                c.pre_filter,
                Some(PreFilterDisposition::BelowVoteThreshold { .. })
            )
        }) {
            out.vote_filtered += 1;
            (
                LossStage::VoteFiltered,
                "candidate dropped by pre-filter voting before verification",
            )
        } else if reached
            .iter()
            .all(|c| c.status == VerificationStatus::Rejected)
        {
            out.verifier_rejected += 1;
            (
                LossStage::VerifierRejected,
                "verifier rejected every candidate on the labelled lines",
            )
        } else {
            out.verifier_unresolved += 1;
            (
                LossStage::VerifierUnresolved,
                "candidate left unresolved or pending without confirmation",
            )
        };
        attributions.push(DefectAttribution {
            case_id: case_id.to_owned(),
            defect_id: label.defect_id(case_id, idx),
            stage,
            detail: detail.to_owned(),
        });
    }
    (out, attributions)
}

/// Lowest, mean and highest value of a rate over the runs that have it.
#[derive(Serialize, Debug, PartialEq)]
pub(super) struct Range {
    min: f64,
    mean: f64,
    max: f64,
}

/// How the main rates vary between the 1st, 2nd, … review of every case.
#[derive(Serialize, Default, Debug, PartialEq)]
pub(super) struct Spread {
    pub(super) recall: Option<Range>,
    pub(super) clean_false_finding_rate: Option<Range>,
    pub(super) unknown_kept_rate: Option<Range>,
}

impl Spread {
    /// `runs`: finished totals of each run index across the suite.
    pub(super) fn of(runs: &[Totals]) -> Self {
        let range = |rate: fn(&Totals) -> Option<f64>| {
            let values: Vec<f64> = runs.iter().filter_map(rate).collect();
            (!values.is_empty()).then(|| Range {
                min: values.iter().copied().fold(f64::INFINITY, f64::min),
                mean: values.iter().sum::<f64>()
                    / f64::from(u32::try_from(values.len()).unwrap_or(u32::MAX)),
                max: values.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            })
        };
        Self {
            recall: range(|t| t.recall),
            clean_false_finding_rate: range(|t| t.clean_false_finding_rate),
            unknown_kept_rate: range(|t| t.unknown_kept_rate),
        }
    }
}
