//! `sych config learn`: settled findings no rule covered, grouped without a model into
//! recurring clusters. Only a cluster seen often enough, on at least two changes, reaches the one
//! model call ([`prompt`]); what it proposes is checked by the policy's own validators
//! ([`propose`]) and applied only on request.

mod human;
mod human_analysis;
mod human_prompt;
mod human_propose;
mod prompt;
mod propose;

use std::cmp::Reverse;
use std::collections::BTreeSet;

pub use human::{
    ConflictNotice, FilterStats, HistoricalChange, HumanCluster, HumanClusterReport,
    HumanReviewComment, OverlapNotice, ScopePreview, analyze_human_comments, scope_preview,
};
pub use human_prompt::{HUMAN_LEARN, HumanCandidate, HumanLearnAnswer, human_prompt};
pub use human_propose::{HumanProposal, propose_human};
pub use prompt::{Candidate, LEARN, LearnAnswer, LearnedEffect, LearnedRule, prompt};
pub use propose::{Appended, Proposal, propose};
pub(crate) use propose::{append, yaml};

use crate::FindingCategory;
use crate::publication::{count_shared, informative_tokens};
use crate::suggest::directory_glob;

/// Clusters sent in the one call, the largest first.
const MAX_CLUSTERS: usize = 8;

/// A settled finding without a rule: `RESOLVED`, or `DISMISSED` with its latest
/// `FALSE_POSITIVE`/`WONT_FIX` rationale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettledFinding {
    pub id: i64,
    pub change_id: i64,
    pub category: FindingCategory,
    pub path: String,
    pub title: String,
    /// `RESOLVED` or `DISMISSED`.
    pub state: String,
    pub rationale: Option<String>,
}

/// Findings of one category under one directory whose titles share their informative words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cluster {
    /// `c1`, `c2`, … in the order sent.
    pub id: String,
    pub category: FindingCategory,
    /// `dir/**`, or `*` for files at the root.
    pub glob: String,
    /// The informative words of its first finding's title.
    pub words: BTreeSet<String>,
    pub findings: Vec<SettledFinding>,
    /// Distinct changes among `findings`.
    pub changes: usize,
}

fn similar(seed: &BTreeSet<String>, words: &BTreeSet<String>) -> bool {
    let shorter = seed.len().min(words.len());
    let shared = count_shared(seed, words);
    shared >= shorter.min(2) && shared * 2 >= shorter
}

/// The recurring clusters of `findings` (in id order): at least `min_occurrences` findings on at
/// least two changes. A dismissal without a rationale and a title without informative words
/// say nothing and are left out.
pub fn clusters(findings: &[SettledFinding], min_occurrences: usize) -> Vec<Cluster> {
    let mut all: Vec<Cluster> = Vec::new();
    for f in findings {
        let explained =
            f.state == "RESOLVED" || f.rationale.as_deref().is_some_and(|r| !r.trim().is_empty());
        let words = informative_tokens(&f.title);
        if !explained || words.is_empty() {
            continue;
        }

        // shortcut: a directory named like a glob shares `*` with the root, rare enough to keep.
        let glob = directory_glob(&f.path).unwrap_or_else(|| "*".into());
        let found = all
            .iter_mut()
            .find(|c| c.category == f.category && c.glob == glob && similar(&c.words, &words));
        match found {
            Some(c) => c.findings.push(f.clone()),
            None => all.push(Cluster {
                id: String::new(),
                category: f.category,
                glob,
                words,
                findings: vec![f.clone()],
                changes: 0,
            }),
        }
    }
    for c in &mut all {
        let changes: BTreeSet<i64> = c.findings.iter().map(|f| f.change_id).collect();
        c.changes = changes.len();
    }
    all.retain(|c| c.findings.len() >= min_occurrences.max(1) && c.changes >= 2);
    // Stable: equal sizes keep the order of their first finding.
    all.sort_by_key(|c| Reverse(c.findings.len()));
    all.truncate(MAX_CLUSTERS);
    for (i, c) in all.iter_mut().enumerate() {
        c.id = format!("c{}", i + 1);
    }
    all
}

#[cfg(test)]
#[path = "human_tests.rs"]
mod human_tests;

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn settled(id: i64, change: i64, path: &str, title: &str) -> SettledFinding {
        SettledFinding {
            id,
            change_id: change,
            category: FindingCategory::Defect,
            path: path.into(),
            title: title.into(),
            state: "DISMISSED".into(),
            rationale: Some("the pool retries it".into()),
        }
    }

    #[test]
    fn recurring_titles_under_one_directory_on_two_changes_make_a_cluster() {
        let findings = [
            settled(1, 10, "src/db/a.rs", "Connection error is not retried"),
            settled(
                2,
                11,
                "src/db/b.rs",
                "Connection errors are never retried here",
            ),
            settled(
                3,
                11,
                "src/db/c.rs",
                "Retried connection error loses the request",
            ),
            // Another directory, another topic, and a dismissal with no reason.
            settled(4, 12, "src/api/a.rs", "Connection error is not retried"),
            settled(5, 12, "src/db/d.rs", "Unused import"),
            SettledFinding {
                rationale: Some("  ".into()),
                ..settled(6, 13, "src/db/e.rs", "Connection error is not retried")
            },
        ];
        let found = clusters(&findings, 3);
        assert_eq!(found.len(), 1, "{found:?}");
        let c = &found[0];
        assert_eq!(
            (c.id.as_str(), c.glob.as_str(), c.changes),
            ("c1", "src/db/**", 2)
        );
        assert_eq!(
            c.findings.iter().map(|f| f.id).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!(clusters(&findings, 4), []);
    }

    #[test]
    fn one_change_is_not_a_pattern() {
        let findings = [
            settled(1, 10, "src/a.rs", "Missing timeout on HTTP client"),
            settled(2, 10, "src/b.rs", "HTTP client without timeout"),
            settled(3, 10, "src/c.rs", "Timeout missing on HTTP client"),
        ];
        assert_eq!(clusters(&findings, 2), []);
    }
}
