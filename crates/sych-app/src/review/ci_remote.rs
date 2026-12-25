//! Read-only GitHub Check Runs and GitLab pipeline/job collection for local remote reviews
//! (`#214`/`#215`) when `--ci-checks` is requested or trusted `ci.expected_checks` is configured.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use sych_adapters::ci::normalize::{
    NormalizeContext, combined_config_hash, normalize_github_check_runs, normalize_gitlab_jobs,
    snapshot_ci_config_hashes,
};
use sych_adapters::git::{LocalSnapshot, fetch_commits, fetch_ref_commit};
use sych_adapters::github::GithubReader;
use sych_adapters::gitlab::{GitlabJob, GitlabPipeline, GitlabReader};
use sych_core::config::ExpectedCheck;
use sych_core::{
    CiCheckRun, CiConfigExpectation, CiGap, CiProvider, Sha256Digest, Timestamp, glob_match,
};

use super::request::RemoteCiContext;
use crate::storage::block_on;

const MERGE_FETCH_TIMEOUT: Duration = Duration::from_secs(60);

/// Builds [`CiConfigExpectation`] entries for expected checks whose `applies_to` matches changed
/// paths in `snap` (or all expected checks when `applies_to` is empty).
pub(super) fn applicable_expectations(
    snap: &LocalSnapshot,
    expected_checks: &[ExpectedCheck],
    config_hashes: &BTreeMap<String, Sha256Digest>,
) -> Vec<CiConfigExpectation> {
    let paths: Vec<&str> = snap
        .manifest
        .files
        .iter()
        .filter_map(|f| f.new.as_ref().or(f.old.as_ref()))
        .map(|s| s.path.as_str())
        .collect();
    expected_checks
        .iter()
        .filter(|c| {
            c.applies_to.is_empty()
                || c.applies_to
                    .iter()
                    .any(|g| paths.iter().any(|p| glob_match(g, p)))
        })
        .map(|c| CiConfigExpectation {
            name: c.name.clone(),
            workflow: c.workflow.clone(),
            stage: c.stage.clone(),
            toolchain: c.toolchain.clone(),
            target: c.target.clone(),
            environment: c.environment.clone(),
            command: c.command.clone(),
            features: c.features.clone(),
            config_sha256: combined_config_hash(
                config_hashes,
                c.workflow.as_deref(),
                &c.config_files,
            ),
            require_artifact: c.require_artifact,
        })
        .collect()
}

/// Fetches and normalizes GitHub check runs or GitLab pipeline jobs for a remote CLI target.
/// Network/API failures never abort the review; they become concrete `CI_UNAVAILABLE` gaps.
pub(super) fn collect_remote_checks(
    remote: &RemoteCiContext,
    snap: &LocalSnapshot,
    mirror: &Path,
    expected_checks: &[ExpectedCheck],
    now: Timestamp,
) -> (Vec<CiCheckRun>, Vec<CiGap>) {
    let extra_paths: Vec<String> = expected_checks
        .iter()
        .flat_map(|c| {
            c.workflow
                .iter()
                .cloned()
                .chain(c.config_files.iter().cloned())
        })
        .collect();
    let config_hashes = snapshot_ci_config_hashes(snap, &extra_paths);
    let expectations = applicable_expectations(snap, expected_checks, &config_hashes);
    let result = block_on(async {
        match remote.provider {
            CiProvider::Github => {
                collect_github(remote, snap, mirror, &config_hashes, &expectations).await
            }
            CiProvider::Gitlab => {
                collect_gitlab(remote, snap, mirror, &config_hashes, &expectations, now).await
            }
            CiProvider::Local => Ok((Vec::new(), Vec::new())),
        }
    });
    match result {
        Ok(Ok(out)) => out,
        Ok(Err(err)) => (
            Vec::new(),
            vec![CiGap {
                report: remote.repository.clone(),
                code: "CI_UNAVAILABLE".into(),
                detail: err,
            }],
        ),
        Err(err) => (
            Vec::new(),
            vec![CiGap {
                report: remote.repository.clone(),
                code: "CI_UNAVAILABLE".into(),
                detail: err.to_string(),
            }],
        ),
    }
}

async fn collect_github(
    remote: &RemoteCiContext,
    snap: &LocalSnapshot,
    mirror: &Path,
    config_hashes: &BTreeMap<String, Sha256Digest>,
    expectations: &[CiConfigExpectation],
) -> Result<(Vec<CiCheckRun>, Vec<CiGap>), String> {
    let reader =
        GithubReader::new(&remote.api_base, remote.token.clone()).map_err(|e| e.to_string())?;
    let runs = reader
        .commit_check_runs(&remote.owner, &remote.repo, snap.snapshot.head.hex())
        .await
        .map_err(|e| e.to_string())?;
    let normalized = normalize_github_check_runs(
        &NormalizeContext {
            provider_instance: &remote.host,
            repository: &remote.repository,
            snapshot: &snap.snapshot,
            mirror: Some(mirror),
            config_hashes,
            expectations,
        },
        &runs,
    );
    Ok(finish_checks(
        normalized,
        expectations,
        snap.snapshot.head.hex(),
    ))
}

async fn collect_gitlab(
    remote: &RemoteCiContext,
    snap: &LocalSnapshot,
    mirror: &Path,
    config_hashes: &BTreeMap<String, Sha256Digest>,
    expectations: &[CiConfigExpectation],
    now: Timestamp,
) -> Result<(Vec<CiCheckRun>, Vec<CiGap>), String> {
    let Some(project_id) = remote.project_id else {
        return Err("missing GitLab project_id for CI job lookup".into());
    };
    let reader =
        GitlabReader::new(&remote.api_base, remote.token.clone()).map_err(|e| e.to_string())?;
    let pipelines: Vec<GitlabPipeline> = match remote.pull_number {
        Some(iid) => reader
            .mr_pipelines(project_id, iid)
            .await
            .map_err(|e| e.to_string())?,
        None => reader
            .commit_pipelines(project_id, snap.snapshot.head.hex())
            .await
            .map_err(|e| e.to_string())?,
    };
    if pipelines.is_empty() {
        return Ok(finish_checks(
            Vec::new(),
            expectations,
            snap.snapshot.head.hex(),
        ));
    }

    // Pick the newest pipeline (highest ID) matching this MR or commit; also fetch any synthetic
    // merge commit into the mirror so `verify_commit_binding` can inspect its Git parents.
    let latest_pipeline = pipelines
        .iter()
        .max_by_key(|p| p.id)
        .cloned()
        .ok_or_else(|| "no GitLab pipelines found".to_owned())?;
    if !latest_pipeline
        .sha
        .eq_ignore_ascii_case(snap.snapshot.head.hex())
    {
        fetch_synthetic_merge_commit(remote, mirror, &latest_pipeline);
    }

    let jobs: Vec<GitlabJob> = reader
        .pipeline_jobs(project_id, latest_pipeline.id)
        .await
        .map_err(|e| e.to_string())?;
    let normalized = normalize_gitlab_jobs(
        &NormalizeContext {
            provider_instance: &remote.host,
            repository: &remote.repository,
            snapshot: &snap.snapshot,
            mirror: Some(mirror),
            config_hashes,
            expectations,
        },
        &[latest_pipeline],
        &jobs,
        now,
    );
    Ok(finish_checks(
        normalized,
        expectations,
        snap.snapshot.head.hex(),
    ))
}

fn fetch_synthetic_merge_commit(
    remote: &RemoteCiContext,
    mirror: &Path,
    pipeline: &GitlabPipeline,
) {
    let auth = remote
        .token
        .as_ref()
        .map(|t| (remote.fetch_user, t.expose()));
    let sha = pipeline.sha.as_str();
    if fetch_commits(mirror, &remote.clone_url, auth, &[sha], MERGE_FETCH_TIMEOUT).is_ok() {
        return;
    }

    if let Some(ref_name) = pipeline.ref_name.as_deref()
        && (ref_name.starts_with("refs/merge-requests/") || ref_name.starts_with("refs/pull/"))
    {
        let _ = fetch_ref_commit(
            mirror,
            &remote.clone_url,
            auth,
            ref_name,
            sha,
            MERGE_FETCH_TIMEOUT,
        );
    }
}

fn finish_checks(
    normalized: Vec<CiCheckRun>,
    expectations: &[CiConfigExpectation],
    head_sha: &str,
) -> (Vec<CiCheckRun>, Vec<CiGap>) {
    let mut gaps = Vec::new();
    for exp in expectations {
        if !normalized.iter().any(|c| c.name == exp.name) {
            gaps.push(CiGap {
                report: exp.name.clone(),
                code: "CI_JOB_MISSING".into(),
                detail: format!("no CI check or job `{}` found for {}", exp.name, head_sha),
            });
        }
    }
    for check in &normalized {
        if let Some(gap) = check.to_gap() {
            gaps.push(gap);
        }
    }
    (normalized, gaps)
}
