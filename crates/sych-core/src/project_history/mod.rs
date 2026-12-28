//! Project review history: comparing a project review with an earlier one by
//! [`Finding::fingerprint`], classifying findings as `NEW`, `REMAINING`, `FIXED` or
//! `NOT_COMPARABLE`. A finding outside the paths or coverage of either run stays `NOT_COMPARABLE`
//! and never becomes `FIXED` or `NEW`.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::scan::{HIDDEN_TEXT, SECRET, SUPPLY_CHAIN};
use crate::{
    Coverage, ExecutionOutcome, Finding, FindingCategory, FindingId, GitObjectId, RepoPath,
    ReviewResult, RunFacts, RunId, Severity, Sha256Digest, Timestamp, neutralize_prose,
    ordered_findings,
};

mod coverage;
#[cfg(test)]
mod tests;

use coverage::{CoverageIndex, FindingOrigin, classify_finding};

/// Subject of a comparability check against a project review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparabilitySubject<'a> {
    pub path: Option<&'a str>,
    pub rule_id: Option<&'a str>,
    pub category: FindingCategory,
    pub lint_tool: Option<&'a str>,
}

/// Whether a project review comparably covered an earlier finding's paths and check class.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Comparability {
    Comparable { file_present: bool },
    NotComparable { reason: String },
}

/// Evaluates whether a completed project review comparably covered `subject`.
pub fn check_comparability(
    run: &RunCoverage<'_>,
    subject: &ComparabilitySubject<'_>,
) -> Comparability {
    match run.result.coverage {
        Coverage::Partial => {
            return Comparability::NotComparable {
                reason: "project review coverage was partial".into(),
            };
        }
        Coverage::Unavailable => {
            return Comparability::NotComparable {
                reason: "project review coverage was unavailable".into(),
            };
        }
        Coverage::CompleteForScope => {}
    }

    let paths: Vec<RepoPath> = subject
        .path
        .and_then(|p| p.parse::<RepoPath>().ok())
        .into_iter()
        .collect();
    let index = CoverageIndex::new(run);
    let file_present = index.file_present(&paths);

    // Policy rules evaluated via obligations are checked explicitly by the caller once path and
    // exclusion coverage holds, so they do not depend on model adapter names alone.
    let is_obligation_rule = subject.rule_id.is_some_and(|r| {
        !matches!(r, SECRET | HIDDEN_TEXT | SUPPLY_CHAIN)
            && !r.starts_with("DB-")
            && !r.starts_with("ARCH-")
            && run.result.obligations.iter().any(|o| o.rule_id == r)
    });
    let origin = if let Some(rule) = subject.rule_id {
        if matches!(rule, SECRET | HIDDEN_TEXT | SUPPLY_CHAIN) {
            FindingOrigin::Security
        } else if rule.starts_with("DB-") {
            FindingOrigin::DbSchema
        } else if rule.starts_with("ARCH-") {
            FindingOrigin::Architecture { project: None }
        } else if is_obligation_rule {
            // Check path, exclusions, fixtures, and execution completion without rejecting
            // deterministic/rule-assessed obligations on model adapter names.
            FindingOrigin::Security
        } else {
            FindingOrigin::Model
        }
    } else if let Some(tool) = subject.lint_tool {
        FindingOrigin::Lint { tool }
    } else {
        FindingOrigin::Model
    };

    if is_obligation_rule
        && file_present
        && matches!(
            run.result.execution_outcome,
            ExecutionOutcome::LimitReached | ExecutionOutcome::RetriesExhausted
        )
    {
        return Comparability::NotComparable {
            reason: "project review stopped before completing evaluation".into(),
        };
    }

    match index.gap_for_paths(&paths, &origin, None, "project review") {
        Some(reason) => Comparability::NotComparable { reason },
        None => Comparability::Comparable { file_present },
    }
}

/// Trend status of a finding compared with a previous project review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HistoryStatus {
    New,
    Remaining,
    Fixed,
    NotComparable,
}

/// Counts of findings in each history bucket.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryCounts {
    pub new: u64,
    pub remaining: u64,
    pub fixed: u64,
    pub not_comparable: u64,
}

/// Summary of one finding in a project-history list (`new`, `remaining`, `fixed` or
/// `not_comparable`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryFinding {
    pub finding_id: FindingId,
    pub fingerprint: Sha256Digest,
    pub category: FindingCategory,
    pub severity: Severity,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<RepoPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// Why the finding could not be compared across runs (`not_comparable` entries).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Comparison of a project review against an earlier project review in the store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectHistory {
    /// `--path` globs of this project review; empty for the whole head.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Earlier project review compared against; `None` on the first project review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compared_run_id: Option<RunId>,
    /// Head commit of the compared run when its snapshot was still retained.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compared_head: Option<GitObjectId>,
    /// Creation timestamp of the compared run's result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::primitives::TimestampSchema>")]
    pub compared_at: Option<Timestamp>,
    /// `--path` globs of the compared run when known (`Some([])` = whole head; `None` = pruned
    /// snapshot of an older run without recorded paths).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compared_paths: Option<Vec<String>>,
    pub counts: HistoryCounts,
    /// Current findings absent from the compared run where both runs covered them.
    #[serde(default)]
    pub new: Vec<HistoryFinding>,
    /// Current findings also present in the compared run.
    #[serde(default)]
    pub remaining: Vec<HistoryFinding>,
    /// Baseline findings gone from this run where both runs covered them.
    #[serde(default)]
    pub fixed: Vec<HistoryFinding>,
    /// Findings from either run outside the paths or coverage of the other run.
    #[serde(default)]
    pub not_comparable: Vec<HistoryFinding>,
}

impl ProjectHistory {
    /// History recorded on the first project review when no matching earlier run exists.
    pub fn first(paths: Vec<String>) -> Self {
        Self {
            paths,
            compared_run_id: None,
            compared_head: None,
            compared_at: None,
            compared_paths: None,
            counts: HistoryCounts::default(),
            new: Vec::new(),
            remaining: Vec::new(),
            fixed: Vec::new(),
            not_comparable: Vec::new(),
        }
    }

    /// Returns a copy whose human-readable fields have been redacted and neutralized for reports.
    #[must_use]
    pub fn clean(&self) -> Self {
        let clean_entry = |entry: &HistoryFinding| HistoryFinding {
            finding_id: entry.finding_id,
            fingerprint: entry.fingerprint.clone(),
            category: entry.category,
            severity: entry.severity,
            title: neutralize_prose(&entry.title),
            rule_id: entry.rule_id.as_deref().map(neutralize_prose),
            path: entry.path.clone(),
            line: entry.line,
            reason: entry.reason.as_deref().map(neutralize_prose),
        };
        Self {
            paths: self.paths.iter().map(|p| neutralize_prose(p)).collect(),
            compared_run_id: self.compared_run_id,
            compared_head: self.compared_head.clone(),
            compared_at: self.compared_at,
            compared_paths: self
                .compared_paths
                .as_ref()
                .map(|paths| paths.iter().map(|p| neutralize_prose(p)).collect()),
            counts: self.counts,
            new: self.new.iter().map(clean_entry).collect(),
            remaining: self.remaining.iter().map(clean_entry).collect(),
            fixed: self.fixed.iter().map(clean_entry).collect(),
            not_comparable: self.not_comparable.iter().map(clean_entry).collect(),
        }
    }

    /// History status of a current-run finding, or `None` on a first project review.
    pub fn status_of(&self, finding: &Finding) -> Option<HistoryStatus> {
        self.compared_run_id?;
        let matches = |entry: &HistoryFinding| {
            entry.finding_id == finding.id && entry.fingerprint == finding.fingerprint
        };
        if self.new.iter().any(matches) {
            Some(HistoryStatus::New)
        } else if self.remaining.iter().any(matches) {
            Some(HistoryStatus::Remaining)
        } else if self.not_comparable.iter().any(matches) {
            Some(HistoryStatus::NotComparable)
        } else {
            None
        }
    }
}

/// Coverage inputs of one project review side used by [`compare`].
pub struct RunCoverage<'a> {
    pub result: &'a ReviewResult,
    /// `--path` globs of the run (`Some(&[])` = whole head, `None` = unknown).
    pub paths: Option<&'a [String]>,
    /// Active `review.fixture_paths` globs when known.
    pub fixture_paths: &'a [String],
    /// Stored run facts when available.
    pub facts: Option<&'a RunFacts>,
}

fn entry(finding: &Finding, reason: Option<String>) -> HistoryFinding {
    let first = finding.anchors.first();
    let path = first
        .map(|a| a.path.clone())
        .or_else(|| finding.scope.parse::<RepoPath>().ok());
    let line = first.map(|a| a.start_line);
    HistoryFinding {
        finding_id: finding.id,
        fingerprint: finding.fingerprint.clone(),
        category: finding.category,
        severity: finding.severity,
        title: finding.title.clone(),
        rule_id: finding.rule_id.clone(),
        path,
        line,
        reason,
    }
}

/// Compares `current` with `previous` by [`Finding::fingerprint`].
///
/// Findings present in both runs are `REMAINING`. Findings present in only one run are `NEW` (in
/// `current`) or `FIXED` (in `previous`) only when the other run's paths and coverage included
/// them; otherwise they are recorded as `NOT_COMPARABLE`.
pub fn compare(
    current: &RunCoverage<'_>,
    previous: &RunCoverage<'_>,
    previous_head: Option<GitObjectId>,
) -> ProjectHistory {
    let curr_index = CoverageIndex::new(current);
    let prev_index = CoverageIndex::new(previous);
    let curr_fps: BTreeSet<&Sha256Digest> = current
        .result
        .findings
        .iter()
        .map(|f| &f.fingerprint)
        .collect();
    let prev_fps: BTreeSet<&Sha256Digest> = previous
        .result
        .findings
        .iter()
        .map(|f| &f.fingerprint)
        .collect();

    let mut new = Vec::new();
    let mut remaining = Vec::new();
    let mut fixed = Vec::new();
    let mut not_comparable = Vec::new();

    for finding in ordered_findings(&current.result.findings) {
        if prev_fps.contains(&finding.fingerprint) {
            remaining.push(entry(finding, None));
            continue;
        }

        let origin = classify_finding(finding, current.facts);
        match prev_index.gap_for(finding, &origin, current.paths, "compared run") {
            Some(reason) => not_comparable.push(entry(finding, Some(reason))),
            None => new.push(entry(finding, None)),
        }
    }

    for finding in ordered_findings(&previous.result.findings) {
        if curr_fps.contains(&finding.fingerprint) {
            continue;
        }

        let origin = classify_finding(finding, previous.facts);
        match curr_index.gap_for(finding, &origin, previous.paths, "current run") {
            Some(reason) => not_comparable.push(entry(finding, Some(reason))),
            None => fixed.push(entry(finding, None)),
        }
    }

    let counts = HistoryCounts {
        new: new.len() as u64,
        remaining: remaining.len() as u64,
        fixed: fixed.len() as u64,
        not_comparable: not_comparable.len() as u64,
    };
    ProjectHistory {
        paths: current.paths.map(<[String]>::to_vec).unwrap_or_default(),
        compared_run_id: Some(previous.result.run_id),
        compared_head: previous_head,
        compared_at: Some(previous.result.created_at),
        compared_paths: previous.paths.map(<[String]>::to_vec),
        counts,
        new,
        remaining,
        fixed,
        not_comparable,
    }
}
