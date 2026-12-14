//! Resolving and attaching project review trend comparisons from stored runs.

use std::fmt::Display;

use sych_core::project_history::{self, ProjectHistory, RunCoverage};
use sych_core::{ProjectScope, ReviewResult, RunFacts, RunId, SourceSnapshot};
use sych_storage::{Partition, Storage, StorageError};

use super::session::Stopped;

const MAX_PROJECT_HISTORY_LOOKBACK: i64 = 500;

/// Earlier completed project review loaded from the store for trend comparison.
pub(super) struct ComparedProjectRun {
    result: ReviewResult,
    snapshot: Option<SourceSnapshot>,
    facts: Option<RunFacts>,
}

/// Resolves the earlier project review to compare against: explicit `--compare RUN`, or the
/// latest completed project review of this repository with the same `--path` filters (scanning up
/// to [`MAX_PROJECT_HISTORY_LOOKBACK`] recent completed project runs). If an earlier project run
/// exists whose scope is unrecoverable (snapshot pruned, pre-history result) and no exact match
/// is found, it is returned so findings stay `NOT_COMPARABLE` rather than looking like a first
/// review.
pub(super) async fn resolve_compare(
    storage: &Storage,
    partition: &Partition,
    scope: &ProjectScope,
    compare: Option<RunId>,
) -> Result<Option<ComparedProjectRun>, Stopped> {
    let failed = |e: &dyn Display| Stopped::Failed(e.to_string());
    if let Some(target_run) = compare {
        let Some(change_key) = storage
            .run_change_key(partition, target_run)
            .await
            .map_err(|e| failed(&e))?
        else {
            return Err(Stopped::Invalid(format!(
                "--compare {target_run} is not a run of this repository in the store"
            )));
        };
        let result = match storage.load_result(&partition.tenant_id, target_run).await {
            Ok(result) => result,
            Err(StorageError::NotCompleted { state, .. }) => {
                return Err(Stopped::Invalid(format!(
                    "--compare {target_run} has no completed review result (state {state})"
                )));
            }
            Err(err) => return Err(failed(&err)),
        };
        let snapshot = storage
            .load_artifact::<SourceSnapshot>(&partition.tenant_id, target_run, "source_snapshot")
            .await
            .ok();
        let is_project = change_key.starts_with("project:")
            || snapshot.as_ref().is_some_and(SourceSnapshot::is_project)
            || result.project_history.is_some();
        if !is_project {
            return Err(Stopped::Invalid(format!(
                "--compare {target_run} is not a project review"
            )));
        }

        let facts = storage
            .load_artifact::<RunFacts>(&partition.tenant_id, target_run, "facts")
            .await
            .ok();
        return Ok(Some(ComparedProjectRun {
            result,
            snapshot,
            facts,
        }));
    }

    let want_paths = sorted_paths(&scope.paths);
    let candidates = storage
        .completed_project_runs(partition, None, MAX_PROJECT_HISTORY_LOOKBACK)
        .await
        .map_err(|e| failed(&e))?;
    let mut unknown_scope_fallback: Option<(RunId, ReviewResult)> = None;
    for run_id in candidates {
        let result = match storage.load_result(&partition.tenant_id, run_id).await {
            Ok(result) => result,
            Err(err) => {
                tracing::warn!(run = %run_id, error = %err, "skipping unreadable project history candidate");
                continue;
            }
        };
        let snapshot = storage
            .load_artifact::<SourceSnapshot>(&partition.tenant_id, run_id, "source_snapshot")
            .await
            .ok();
        match stored_project_paths(&result, snapshot.as_ref()) {
            Some(paths) if sorted_paths(&paths) == want_paths => {
                let facts = storage
                    .load_artifact::<RunFacts>(&partition.tenant_id, run_id, "facts")
                    .await
                    .ok();
                return Ok(Some(ComparedProjectRun {
                    result,
                    snapshot,
                    facts,
                }));
            }
            Some(_) => {}
            None => {
                if unknown_scope_fallback.is_none() {
                    unknown_scope_fallback = Some((run_id, result));
                }
            }
        }
    }
    if let Some((run_id, result)) = unknown_scope_fallback {
        let facts = storage
            .load_artifact::<RunFacts>(&partition.tenant_id, run_id, "facts")
            .await
            .ok();
        return Ok(Some(ComparedProjectRun {
            result,
            snapshot: None,
            facts,
        }));
    }

    Ok(None)
}

/// Builds [`ProjectHistory`] for `result` compared against `compared`, or a baseline record
/// when no earlier matching project review exists.
pub(super) fn build_history(
    scope: &ProjectScope,
    result: &ReviewResult,
    fixture_paths: &[String],
    facts: &RunFacts,
    compared: Option<&ComparedProjectRun>,
) -> ProjectHistory {
    match compared {
        Some(prev) => {
            let prev_paths = stored_project_paths(&prev.result, prev.snapshot.as_ref());
            let prev_fixtures = if prev.result.policy_snapshot_id == result.policy_snapshot_id {
                fixture_paths
            } else {
                &[]
            };
            project_history::compare(
                &RunCoverage {
                    result,
                    paths: Some(&scope.paths),
                    fixture_paths,
                    facts: Some(facts),
                },
                &RunCoverage {
                    result: &prev.result,
                    paths: prev_paths.as_deref(),
                    fixture_paths: prev_fixtures,
                    facts: prev.facts.as_ref(),
                },
                prev.snapshot.as_ref().map(|s| s.head.clone()),
            )
        }
        None => ProjectHistory::first(scope.paths.clone()),
    }
}

fn sorted_paths(paths: &[String]) -> Vec<&str> {
    let mut sorted: Vec<&str> = paths.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    sorted.dedup();
    sorted
}

fn stored_project_paths(
    result: &ReviewResult,
    snapshot: Option<&SourceSnapshot>,
) -> Option<Vec<String>> {
    if let Some(scope) = snapshot.and_then(|s| s.project.as_ref()) {
        return Some(scope.paths.clone());
    }

    result.project_history.as_ref().map(|h| h.paths.clone())
}
