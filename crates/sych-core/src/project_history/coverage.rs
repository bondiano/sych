//! Comparability checks for project review history: path filters, exclusions, fixture filters,
//! and check-class coverage across two project reviews.

use std::collections::{BTreeMap, BTreeSet};

use super::RunCoverage;
use crate::scan::{HIDDEN_TEXT, SECRET, SUPPLY_CHAIN};
use crate::{
    BackendStatus, Coverage, ExecutionOutcome, Finding, RepoPath, ReviewResult, RunFacts, Support,
    glob_match,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FindingOrigin<'a> {
    Security,
    Architecture {
        project: Option<&'a str>,
    },
    Lint {
        tool: &'a str,
    },
    DbSchema,
    Model,
    /// Origin could not be determined because the run's `facts` artifact was unavailable.
    Unknown,
}

pub(super) fn classify_finding<'a>(
    finding: &'a Finding,
    facts: Option<&'a RunFacts>,
) -> FindingOrigin<'a> {
    if let Some(rule) = finding.rule_id.as_deref() {
        if matches!(rule, SECRET | HIDDEN_TEXT | SUPPLY_CHAIN) {
            return FindingOrigin::Security;
        }

        if rule.starts_with("DB-") {
            return FindingOrigin::DbSchema;
        }
    }

    if let Some(facts) = facts {
        if let Some(arch) = facts
            .architecture
            .iter()
            .find(|a| finding.evidence_ids.contains(&a.evidence_id()))
        {
            return FindingOrigin::Architecture {
                project: Some(arch.project.as_str()),
            };
        }

        if let Some(lint) = facts
            .lint
            .iter()
            .find(|l| finding.evidence_ids.contains(&l.evidence_id()))
        {
            return FindingOrigin::Lint {
                tool: lint.producer.name.as_str(),
            };
        }
    }

    if finding
        .rule_id
        .as_deref()
        .is_some_and(|rule| rule.starts_with("ARCH-"))
    {
        return FindingOrigin::Architecture {
            project: (!finding.scope.is_empty()).then_some(finding.scope.as_str()),
        };
    }

    if finding.support == Support::StaticTrace && finding.rule_id.is_none() {
        // Without stored `facts`, a ruleless `StaticTrace` finding could come from a linter or an
        // architecture check; guessing the tool from the title is unsafe, so keep it `Unknown`.
        return FindingOrigin::Unknown;
    }

    FindingOrigin::Model
}

fn finding_paths(finding: &Finding) -> Vec<RepoPath> {
    if !finding.anchors.is_empty() {
        let mut paths: Vec<RepoPath> = finding.anchors.iter().map(|a| a.path.clone()).collect();
        paths.sort();
        paths.dedup();
        return paths;
    }

    finding.scope.parse::<RepoPath>().into_iter().collect()
}

fn has_real_models(result: &ReviewResult) -> bool {
    !result.provenance.model_adapters.is_empty()
        && result
            .provenance
            .model_adapters
            .iter()
            .any(|adapter| adapter != "fake")
}

pub(super) struct CoverageIndex<'a> {
    run: &'a RunCoverage<'a>,
    excluded: BTreeMap<&'a str, &'a str>,
    unit_paths: BTreeSet<&'a str>,
    real_models: bool,
}

impl<'a> CoverageIndex<'a> {
    pub(super) fn new(run: &'a RunCoverage<'a>) -> Self {
        let mut excluded = BTreeMap::new();
        for gap in run
            .result
            .scope_manifest
            .excluded
            .iter()
            .chain(&run.result.excluded_or_unreviewed)
        {
            excluded
                .entry(gap.path.as_str())
                .or_insert(gap.reason.as_str());
        }
        let unit_paths = run
            .result
            .scope_manifest
            .units
            .iter()
            .flat_map(|u| u.paths.iter().map(RepoPath::as_str))
            .collect();
        Self {
            run,
            excluded,
            unit_paths,
            real_models: has_real_models(run.result),
        }
    }

    /// Returns `Some(reason)` when `finding` (from the opposite run) was outside this run's
    /// paths or coverage, so its absence here cannot prove it was fixed or new.
    pub(super) fn gap_for(
        &self,
        finding: &Finding,
        origin: &FindingOrigin<'_>,
        own_paths: Option<&[String]>,
        label: &str,
    ) -> Option<String> {
        let paths = finding_paths(finding);
        self.gap_for_paths(&paths, origin, own_paths, label)
    }

    pub(super) fn gap_for_paths(
        &self,
        paths: &[RepoPath],
        origin: &FindingOrigin<'_>,
        own_paths: Option<&[String]>,
        label: &str,
    ) -> Option<String> {
        match self.run.paths {
            None => {
                return Some(format!(
                    "{label} path filter is unavailable (snapshot expired)"
                ));
            }
            Some(globs) if !globs.is_empty() => {
                if paths.is_empty() {
                    if own_paths != Some(globs) {
                        return Some(format!(
                            "finding has no file anchor and {label} used different --path filters"
                        ));
                    }
                } else if let Some(outside) = paths
                    .iter()
                    .find(|p| !globs.iter().any(|g| glob_match(g, p.as_str())))
                {
                    return Some(format!("{outside} is outside {label} --path filter"));
                }
            }
            Some(_) => {}
        }

        if self.run.result.coverage == Coverage::Unavailable {
            return Some(format!("{label} coverage was unavailable"));
        }

        for path in paths {
            if let Some(&reason) = self.excluded.get(path.as_str()) {
                // `scan()` still flags a committed secret path (`.env`, private key) as
                // `SEC-SECRET` even though the planner marks its content `SECRET_PATH`.
                let secret_path_still_scanned =
                    *origin == FindingOrigin::Security && reason == "SECRET_PATH";
                if !secret_path_still_scanned {
                    return Some(format!(
                        "{path} was excluded or unreviewed in {label} ({reason})"
                    ));
                }
            }

            if self
                .run
                .fixture_paths
                .iter()
                .any(|g| glob_match(g, path.as_str()))
            {
                return Some(format!("{path} matched review.fixture_paths in {label}"));
            }
        }

        self.origin_gap(paths, origin, label)
    }

    pub(super) fn file_present(&self, paths: &[RepoPath]) -> bool {
        paths.is_empty() || paths.iter().any(|p| self.unit_paths.contains(p.as_str()))
    }

    fn origin_gap(
        &self,
        paths: &[RepoPath],
        origin: &FindingOrigin<'_>,
        label: &str,
    ) -> Option<String> {
        let still_present =
            paths.is_empty() || paths.iter().any(|p| self.unit_paths.contains(p.as_str()));
        match origin {
            FindingOrigin::Security => None,
            FindingOrigin::Architecture { project } => {
                if self
                    .run
                    .result
                    .unresolved_questions
                    .iter()
                    .any(|q| q.contains("ARCHITECTURE_"))
                {
                    return Some(format!("architecture coverage was incomplete in {label}"));
                }

                if still_present && let Some(facts) = self.run.facts {
                    let ready = facts.architecture.iter().any(|a| {
                        a.status == BackendStatus::Ready
                            && project.is_none_or(|p| a.project == p || a.project == ".")
                    });
                    if !ready {
                        return Some(format!(
                            "architecture checks did not cover this project in {label}"
                        ));
                    }
                }

                None
            }
            FindingOrigin::Lint { tool } => {
                if self
                    .run
                    .result
                    .unresolved_questions
                    .iter()
                    .any(|q| q.starts_with("LINT_UNAVAILABLE:") && q.contains(tool))
                {
                    return Some(format!("linter {tool} was unavailable in {label}"));
                }

                if still_present && let Some(facts) = self.run.facts {
                    let checked = facts.lint.iter().any(|l| {
                        l.producer.name == *tool
                            && l.status == BackendStatus::Ready
                            && (paths.is_empty()
                                || paths
                                    .iter()
                                    .all(|p| l.files.iter().any(|f| f == p.as_str())))
                    });
                    if !checked {
                        return Some(format!("linter {tool} did not check this file in {label}"));
                    }
                }

                None
            }
            FindingOrigin::DbSchema => {
                if still_present
                    && let Some(facts) = self.run.facts
                    && !facts
                        .db_schema
                        .iter()
                        .any(|d| d.status == BackendStatus::Ready)
                {
                    return Some(format!("schema lint did not run in {label}"));
                }

                None
            }
            FindingOrigin::Model => {
                if !self.real_models {
                    return Some(format!("{label} ran without models"));
                }

                if still_present
                    && matches!(
                        self.run.result.execution_outcome,
                        ExecutionOutcome::LimitReached | ExecutionOutcome::RetriesExhausted
                    )
                {
                    return Some(format!("{label} stopped before completing model review"));
                }

                None
            }
            FindingOrigin::Unknown => Some(format!(
                "finding origin is unavailable in {label} (facts expired)"
            )),
        }
    }
}
