//! Deterministic candidate clustering and pre-verification vote filtering for multi-reviewer
//! panels. Candidates retain their pre-filter provenance regardless of disposition.

use std::collections::BTreeMap;

use crate::{
    Candidate, CandidateProvenance, CodeRef, FindingCategory, PreFilterDisposition,
    VerificationStatus,
};

/// Line proximity window on the same file and side within which two candidates of the same coarse
/// category join one [`CandidateCluster`]. Small shifts across reviewers stay together without
/// conflating distant hunks.
pub const CLUSTER_LINE_WINDOW: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoarseKind {
    Correctness,
    Advisory,
}

fn coarse_kind(category: FindingCategory) -> CoarseKind {
    match category {
        FindingCategory::Defect | FindingCategory::RuleViolation => CoarseKind::Correctness,
        FindingCategory::Improvement | FindingCategory::Nit => CoarseKind::Advisory,
    }
}

fn near(a: &CodeRef, b: &CodeRef) -> bool {
    a.side == b.side
        && a.path == b.path
        && a.start_line <= b.end_line.saturating_add(CLUSTER_LINE_WINDOW)
        && b.start_line <= a.end_line.saturating_add(CLUSTER_LINE_WINDOW)
}

fn related(a: &Candidate, b: &Candidate) -> bool {
    coarse_kind(a.category) == coarse_kind(b.category)
        && a.anchors
            .iter()
            .any(|ra| b.anchors.iter().any(|rb| near(ra, rb)))
}

/// One deterministic cluster of raw candidates from a reviewer panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateCluster {
    pub id: String,
    pub candidate_indices: Vec<usize>,
    /// Count of distinct reviewer slots represented in this cluster.
    pub votes: u32,
    /// Distinct reviewer-slot provenance entries supporting this cluster, sorted by slot.
    pub supporters: Vec<CandidateProvenance>,
}

/// Appends unique [`CandidateProvenance`] entries from `more` into `dst`, keeping slot order.
pub fn merge_provenance(dst: &mut Vec<CandidateProvenance>, more: &[CandidateProvenance]) {
    for entry in more {
        if !dst.iter().any(|e| {
            e.slot == entry.slot
                && e.profile == entry.profile
                && e.model == entry.model
                && e.attempt_id == entry.attempt_id
        }) {
            dst.push(entry.clone());
        }
    }
    dst.sort_by(|a, b| a.slot.cmp(&b.slot).then_with(|| a.profile.cmp(&b.profile)));
}

fn find(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

fn union(parent: &mut [usize], a: usize, b: usize) {
    let (ra, rb) = (find(parent, a), find(parent, b));
    if ra != rb {
        if ra < rb {
            parent[rb] = ra;
        } else {
            parent[ra] = rb;
        }
    }
}

/// Clusters `candidates` deterministically by anchor proximity (`<= CLUSTER_LINE_WINDOW` lines on
/// the same file and side) and coarse category (`Defect`/`RuleViolation` vs `Improvement`/`Nit`),
/// stamping `cluster_id` and `supporters` onto every candidate.
///
/// Multiple candidates from the same reviewer slot within one cluster count as a single vote.
pub fn cluster_candidates(candidates: &mut [Candidate]) -> Vec<CandidateCluster> {
    let n = candidates.len();
    if n == 0 {
        return Vec::new();
    }

    let mut parent: Vec<usize> = (0..n).collect();
    for i in 0..n {
        for j in (i + 1)..n {
            if related(&candidates[i], &candidates[j]) {
                union(&mut parent, i, j);
            }
        }
    }

    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        let root = find(&mut parent, i);
        groups.entry(root).or_default().push(i);
    }

    let mut clusters = Vec::with_capacity(groups.len());
    for (cluster_idx, (_, indices)) in groups.into_iter().enumerate() {
        let id = format!("cluster-{}", cluster_idx + 1);
        let mut by_slot: BTreeMap<u32, CandidateProvenance> = BTreeMap::new();
        let mut unattributed_slots = 0u32;
        for &idx in &indices {
            match &candidates[idx].provenance {
                Some(prov) => {
                    by_slot.entry(prov.slot).or_insert_with(|| prov.clone());
                }
                None => {
                    unattributed_slots = 1;
                }
            }
        }
        let supporters: Vec<CandidateProvenance> = by_slot.into_values().collect();
        let votes = if supporters.is_empty() {
            unattributed_slots
        } else {
            u32::try_from(supporters.len()).unwrap_or(u32::MAX)
        };
        for &idx in &indices {
            candidates[idx].cluster_id = Some(id.clone());
            candidates[idx].supporters.clone_from(&supporters);
        }
        clusters.push(CandidateCluster {
            id,
            candidate_indices: indices,
            votes,
            supporters,
        });
    }
    clusters
}

/// Splits `candidates` by distinct reviewer vote threshold `min_votes` before verification.
///
/// Returns `(kept, filtered_out)`. Kept candidates receive `PreFilterDisposition::Kept`.
/// Filtered candidates keep their full provenance, receive
/// `PreFilterDisposition::BelowVoteThreshold`, and are marked `VerificationStatus::Rejected` with
/// an explicit limitation so they remain visible in `rejected_candidates`.
pub fn filter_by_votes(
    mut candidates: Vec<Candidate>,
    min_votes: u32,
) -> (Vec<Candidate>, Vec<Candidate>) {
    let clusters = cluster_candidates(&mut candidates);
    let votes_by_id: BTreeMap<String, u32> =
        clusters.into_iter().map(|c| (c.id, c.votes)).collect();
    let mut kept = Vec::new();
    let mut filtered = Vec::new();
    for mut candidate in candidates {
        let votes = candidate
            .cluster_id
            .as_deref()
            .and_then(|id| votes_by_id.get(id).copied())
            .unwrap_or(1);
        if votes >= min_votes {
            candidate.pre_filter = Some(PreFilterDisposition::Kept);
            kept.push(candidate);
        } else {
            candidate.pre_filter = Some(PreFilterDisposition::BelowVoteThreshold {
                votes,
                threshold: min_votes,
            });
            candidate.verification_status = VerificationStatus::Rejected;
            candidate.limitations.push(format!(
                "filtered before verification: {votes} of {min_votes} required reviewer votes"
            ));
            filtered.push(candidate);
        }
    }
    (kept, filtered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CandidateId, CandidateOrigin, Severity, SourceSide, SourceSnapshotId, sha256};

    fn code_ref(path: &str, start_line: u32, end_line: u32) -> CodeRef {
        CodeRef {
            snapshot_id: SourceSnapshotId(sha256(b"snap")),
            side: SourceSide::Head,
            path: path.parse().expect("valid path"),
            blob_oid: format!("sha1:{}", "a".repeat(40))
                .parse()
                .expect("valid oid"),
            start_line,
            end_line,
            content_sha256: sha256(b"x"),
        }
    }

    fn candidate(
        claim: &str,
        category: FindingCategory,
        anchors: Vec<CodeRef>,
        slot: u32,
        profile: &str,
    ) -> Candidate {
        Candidate {
            id: CandidateId::new_v7(),
            origin: CandidateOrigin::Model,
            category,
            proposed_severity: Severity::Medium,
            claim: claim.into(),
            causal_chain: Vec::new(),
            anchors,
            consequences: Vec::new(),
            conditions: Vec::new(),
            refutation: String::new(),
            evidence_ids: Vec::new(),
            obligation_ids: Vec::new(),
            preference_ids: Vec::new(),
            verification_status: VerificationStatus::Pending,
            limitations: Vec::new(),
            verdicts: Vec::new(),
            provenance: Some(CandidateProvenance {
                slot,
                profile: profile.into(),
                model: Some(format!("model-{profile}")),
                attempt_id: None,
            }),
            cluster_id: None,
            supporters: Vec::new(),
            pre_filter: None,
            invariant: None,
        }
    }

    #[test]
    fn clusters_nearby_same_category_and_counts_distinct_slots_only() {
        let mut all = vec![
            candidate(
                "nil deref on user",
                FindingCategory::Defect,
                vec![code_ref("store.go", 40, 42)],
                0,
                "a",
            ),
            // Same slot on overlapping lines: still 1 vote for slot 0.
            candidate(
                "same slot second note",
                FindingCategory::Defect,
                vec![code_ref("store.go", 41, 43)],
                0,
                "a",
            ),
            // Distinct slot within CLUSTER_LINE_WINDOW (42 + 3 = 45): joins cluster-1, votes = 2.
            candidate(
                "user may be nil",
                FindingCategory::Defect,
                vec![code_ref("store.go", 45, 47)],
                1,
                "b",
            ),
            // Nit on exact same lines: different coarse category -> separate cluster.
            candidate(
                "rename local",
                FindingCategory::Nit,
                vec![code_ref("store.go", 40, 42)],
                2,
                "c",
            ),
            // Distant defect in same file: separate singleton cluster.
            candidate(
                "unchecked error",
                FindingCategory::Defect,
                vec![code_ref("store.go", 90, 92)],
                2,
                "c",
            ),
        ];

        let clusters = cluster_candidates(&mut all);
        assert_eq!(clusters.len(), 3);
        assert_eq!(clusters[0].id, "cluster-1");
        assert_eq!(clusters[0].candidate_indices, vec![0, 1, 2]);
        assert_eq!(clusters[0].votes, 2, "same slot must not vote twice");
        assert_eq!(clusters[0].supporters.len(), 2);

        assert_eq!(clusters[1].id, "cluster-2");
        assert_eq!(clusters[1].candidate_indices, vec![3]);
        assert_eq!(clusters[1].votes, 1);

        assert_eq!(clusters[2].id, "cluster-3");
        assert_eq!(clusters[2].candidate_indices, vec![4]);
        assert_eq!(clusters[2].votes, 1);
    }

    #[test]
    fn filter_by_votes_retains_provenance_on_filtered_singletons() {
        let all = vec![
            candidate(
                "consensus bug",
                FindingCategory::Defect,
                vec![code_ref("a.rs", 10, 12)],
                0,
                "p0",
            ),
            candidate(
                "consensus bug restated",
                FindingCategory::Defect,
                vec![code_ref("a.rs", 11, 13)],
                1,
                "p1",
            ),
            candidate(
                "valid singleton bug",
                FindingCategory::Defect,
                vec![code_ref("b.rs", 50, 52)],
                2,
                "p2",
            ),
        ];

        let (kept, filtered) = filter_by_votes(all, 2);
        assert_eq!(kept.len(), 2);
        assert!(
            kept.iter()
                .all(|c| c.pre_filter == Some(PreFilterDisposition::Kept))
        );

        assert_eq!(filtered.len(), 1);
        let singleton = &filtered[0];
        assert_eq!(singleton.verification_status, VerificationStatus::Rejected);
        assert_eq!(
            singleton.pre_filter,
            Some(PreFilterDisposition::BelowVoteThreshold {
                votes: 1,
                threshold: 2,
            })
        );
        assert_eq!(
            singleton.provenance.as_ref().map(|p| p.slot),
            Some(2),
            "filtered candidate must retain proposer provenance"
        );
    }
}
