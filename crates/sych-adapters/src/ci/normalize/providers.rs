//! Provider-specific normalization of GitHub Check Runs and GitLab pipeline jobs into
//! [`CiCheckRun`] records.

use std::collections::BTreeMap;
use std::path::Path;

use sych_core::{
    CiArtifactStatus, CiCheckOutcome, CiCheckRun, CiCommandConfigIdentity, CiConfigExpectation,
    CiEnvironmentIdentity, CiMatchStatus, CiProvider, SchemaVersion, Sha256Digest, SourceSnapshot,
    Timestamp, evaluate_check_run, safe_http_url, sha256,
};

use super::{
    AGGREGATE_CI_CONFIG_KEY, NormalizeContext, is_github_infra_conclusion, is_gitlab_infra_failure,
    revision_from_binding, verify_commit_binding,
};
use crate::github::CommitCheckRun;
use crate::gitlab::{GitlabJob, GitlabPipeline};

fn map_github_outcome(status: &str, conclusion: Option<&str>) -> (CiCheckOutcome, Option<String>) {
    if status != "completed" {
        return (CiCheckOutcome::Incomplete, None);
    }

    match conclusion {
        Some("success") => (CiCheckOutcome::Passed, None),
        Some("failure") => (CiCheckOutcome::Failed, None),
        Some("skipped" | "neutral") => (CiCheckOutcome::Skipped, None),
        Some("cancelled") => (CiCheckOutcome::Cancelled, None),
        Some(c) if is_github_infra_conclusion(c) => {
            (CiCheckOutcome::InfrastructureFailure, Some(c.to_owned()))
        }
        other => (CiCheckOutcome::Unknown, other.map(str::to_owned)),
    }
}

/// Normalizes GitHub Check Runs into [`CiCheckRun`] records:
/// - deduplicates retries per check name (latest `id` wins, `retried_count` recorded);
/// - verifies `head_sha` / synthetic merge commit parents against `(target_tip, head)`;
/// - classifies skipped, cancelled, incomplete, and infrastructure failures;
/// - preserves validated `html_url` / `details_url` links to original jobs.
#[must_use]
pub fn normalize_github_check_runs(
    ctx: &NormalizeContext<'_>,
    check_runs: &[CommitCheckRun],
) -> Vec<CiCheckRun> {
    let mut by_name: BTreeMap<&str, Vec<&CommitCheckRun>> = BTreeMap::new();
    for run in check_runs {
        by_name.entry(run.name.as_str()).or_default().push(run);
    }

    let mut out = Vec::with_capacity(by_name.len());
    for (name, mut group) in by_name {
        group.sort_by_key(|r| r.id);
        let Some(&latest) = group.last() else {
            continue;
        };
        let attempt = u64::try_from(group.len()).unwrap_or(1);
        let retried_count = u32::try_from(group.len().saturating_sub(1)).unwrap_or(u32::MAX);
        let expected = ctx.expectations.iter().find(|e| e.name == name);
        let binding = verify_commit_binding(
            ctx.mirror,
            Some(latest.head_sha.as_str()),
            ctx.snapshot.head.hex(),
            ctx.snapshot.target_tip.hex(),
            false,
        );
        let revision = revision_from_binding(
            &latest.head_sha,
            ctx.snapshot.head.hex(),
            Some(latest.head_sha.as_str()),
            binding,
        );
        let (outcome, failure_reason) =
            map_github_outcome(&latest.status, latest.conclusion.as_deref());
        let job_url = latest
            .html_url
            .as_deref()
            .and_then(safe_http_url)
            .or_else(|| latest.details_url.as_deref().and_then(safe_http_url));
        let workflow = expected
            .and_then(|e| e.workflow.clone())
            .or_else(|| latest.app.as_ref().and_then(|a| a.slug.clone()));
        let config_sha256 = workflow
            .as_deref()
            .and_then(|w| ctx.config_hashes.get(w).cloned())
            .or_else(|| ctx.config_hashes.get(AGGREGATE_CI_CONFIG_KEY).cloned());
        let mut check = CiCheckRun {
            schema_version: SchemaVersion,
            source_snapshot_id: ctx.snapshot.id.clone(),
            provider: CiProvider::Github,
            provider_instance: ctx.provider_instance.to_owned(),
            repository: ctx.repository.to_owned(),
            external_id: latest.id.to_string(),
            pipeline_or_run_id: latest
                .check_suite
                .as_ref()
                .and_then(|s| s.id)
                .map(|id| id.to_string()),
            attempt,
            retried_count,
            name: latest.name.clone(),
            status: latest.status.clone(),
            raw_conclusion: latest.conclusion.clone(),
            failure_reason,
            outcome,
            allow_failure: None,
            job_url,
            revision,
            environment: CiEnvironmentIdentity {
                provider: CiProvider::Github,
                provider_instance: ctx.provider_instance.to_owned(),
                repository: ctx.repository.to_owned(),
                runner: None,
                toolchain: None,
                target: None,
                environment: None,
            },
            command_config: CiCommandConfigIdentity {
                workflow,
                job_name: latest.name.clone(),
                stage: None,
                event: None,
                command: None,
                features: Vec::new(),
                config_sha256,
            },
            identity_sha256: sha256(b""),
            artifact_status: CiArtifactStatus::NotExpected,
            started_at: latest.started_at.clone(),
            completed_at: latest.completed_at.clone(),
            reused_from: None,
            match_status: CiMatchStatus::Matched,
            limitations: Vec::new(),
        };
        if latest.conclusion.as_deref() == Some("neutral") {
            check
                .limitations
                .push("GitHub check concluded `neutral`: treated as skipped/unverified".into());
        }

        evaluate_check_run(&mut check, ctx.snapshot, expected);
        out.push(check);
    }

    out
}

fn gitlab_artifact_status(job: &GitlabJob, now: Timestamp) -> CiArtifactStatus {
    let Some(file) = &job.artifacts_file else {
        return CiArtifactStatus::NotExpected;
    };
    if let Some(exp) = &job.artifacts_expire_at
        && let Ok(expires_at) = exp.parse::<Timestamp>()
        && expires_at <= now
    {
        return CiArtifactStatus::Expired {
            name: file.filename.clone(),
        };
    }

    CiArtifactStatus::Present {
        name: file.filename.clone(),
        sha256: None,
    }
}

fn is_gitlab_synthetic_merge_ref(ref_name: Option<&str>, source: Option<&str>) -> bool {
    ref_name.is_some_and(|r| r.contains("/merge") || r.contains("/train"))
        || matches!(source, Some("merge_request_event"))
}

fn map_gitlab_outcome(
    status: &str,
    failure_reason: Option<&str>,
) -> (CiCheckOutcome, Option<String>) {
    match status {
        "success" => (CiCheckOutcome::Passed, None),
        "failed" if is_gitlab_infra_failure(failure_reason) => (
            CiCheckOutcome::InfrastructureFailure,
            failure_reason.map(str::to_owned),
        ),
        "failed" => (CiCheckOutcome::Failed, failure_reason.map(str::to_owned)),
        "skipped" | "manual" => (CiCheckOutcome::Skipped, None),
        "canceled" | "cancelled" => (CiCheckOutcome::Cancelled, None),
        "created" | "pending" | "running" | "waiting_for_resource" | "preparing" | "scheduled" => {
            (CiCheckOutcome::Incomplete, None)
        }
        other => (CiCheckOutcome::Unknown, Some(other.to_owned())),
    }
}

fn gitlab_runner_label(job: &GitlabJob) -> Option<String> {
    let from_runner = job.runner.as_ref().and_then(|r| {
        let desc = r.description.as_deref().unwrap_or_default().trim();
        if !desc.is_empty() {
            Some(desc.to_owned())
        } else if !r.tag_list.is_empty() {
            Some(r.tag_list.join(","))
        } else {
            None
        }
    });
    from_runner.or_else(|| (!job.tag_list.is_empty()).then(|| job.tag_list.join(",")))
}

struct GitlabNormContext<'a> {
    provider_instance: &'a str,
    repository: &'a str,
    pipelines: &'a [GitlabPipeline],
    pipeline_by_id: BTreeMap<u64, &'a GitlabPipeline>,
    snapshot: &'a SourceSnapshot,
    mirror: Option<&'a Path>,
    config_sha256: Option<Sha256Digest>,
    expectations: &'a [CiConfigExpectation],
    now: Timestamp,
}

fn normalize_gitlab_job_group(
    ctx: &GitlabNormContext<'_>,
    name: &str,
    mut group: Vec<&GitlabJob>,
) -> Option<CiCheckRun> {
    group.sort_by_key(|j| j.id);
    let latest = *group.last()?;
    let attempt = u64::try_from(group.len()).unwrap_or(1);
    let retried_count = u32::try_from(group.len().saturating_sub(1)).unwrap_or(u32::MAX);
    let expected = ctx.expectations.iter().find(|e| e.name == name);
    let pipeline = latest
        .pipeline
        .as_ref()
        .and_then(|p| ctx.pipeline_by_id.get(&p.id).copied());
    let pipeline_id = latest
        .pipeline
        .as_ref()
        .map(|p| p.id)
        .or_else(|| ctx.pipelines.first().map(|p| p.id));
    let execution_sha = pipeline
        .map(|p| p.sha.as_str())
        .or_else(|| latest.pipeline.as_ref().and_then(|p| p.sha.as_deref()))
        .unwrap_or_default();
    let ref_name = pipeline
        .and_then(|p| p.ref_name.as_deref())
        .or(latest.ref_name.as_deref())
        .or_else(|| latest.pipeline.as_ref().and_then(|p| p.ref_name.as_deref()));
    let source = pipeline
        .and_then(|p| p.source.as_deref())
        .or_else(|| latest.pipeline.as_ref().and_then(|p| p.source.as_deref()));
    let hint_synthetic = is_gitlab_synthetic_merge_ref(ref_name, source)
        && !execution_sha.eq_ignore_ascii_case(ctx.snapshot.head.hex());
    let binding = verify_commit_binding(
        ctx.mirror,
        (!execution_sha.is_empty()).then_some(execution_sha),
        ctx.snapshot.head.hex(),
        ctx.snapshot.target_tip.hex(),
        hint_synthetic,
    );
    let revision = revision_from_binding(
        execution_sha,
        ctx.snapshot.head.hex(),
        (!execution_sha.is_empty()).then_some(execution_sha),
        binding,
    );
    let (outcome, failure_reason) =
        map_gitlab_outcome(&latest.status, latest.failure_reason.as_deref());
    let mut check = CiCheckRun {
        schema_version: SchemaVersion,
        source_snapshot_id: ctx.snapshot.id.clone(),
        provider: CiProvider::Gitlab,
        provider_instance: ctx.provider_instance.to_owned(),
        repository: ctx.repository.to_owned(),
        external_id: latest.id.to_string(),
        pipeline_or_run_id: pipeline_id.map(|id| id.to_string()),
        attempt,
        retried_count,
        name: latest.name.clone(),
        status: latest.status.clone(),
        raw_conclusion: Some(latest.status.clone()),
        failure_reason,
        outcome,
        allow_failure: Some(latest.allow_failure),
        job_url: latest.web_url.as_deref().and_then(safe_http_url),
        revision,
        environment: CiEnvironmentIdentity {
            provider: CiProvider::Gitlab,
            provider_instance: ctx.provider_instance.to_owned(),
            repository: ctx.repository.to_owned(),
            runner: gitlab_runner_label(latest),
            toolchain: None,
            target: None,
            environment: latest.environment.as_ref().and_then(|e| e.name.clone()),
        },
        command_config: CiCommandConfigIdentity {
            workflow: Some(".gitlab-ci.yml".into()),
            job_name: latest.name.clone(),
            stage: latest.stage.clone(),
            event: source.map(str::to_owned),
            command: None,
            features: Vec::new(),
            config_sha256: ctx.config_sha256.clone(),
        },
        identity_sha256: sha256(b""),
        artifact_status: gitlab_artifact_status(latest, ctx.now),
        started_at: latest.started_at.clone(),
        completed_at: latest.finished_at.clone(),
        reused_from: None,
        match_status: CiMatchStatus::Matched,
        limitations: Vec::new(),
    };
    if ref_name.is_some_and(|r| r.contains("/train")) {
        check.limitations.push(
            "GitLab merge train pipeline ref detected; requires exact target_tip+head parent match"
                .into(),
        );
    }

    evaluate_check_run(&mut check, ctx.snapshot, expected);
    Some(check)
}

/// Normalizes GitLab pipeline jobs (from MR pipelines including merged-results pipelines, or commit
/// pipelines) into [`CiCheckRun`] records:
/// - deduplicates retried jobs per job name (highest `job.id` wins, `retried_count` recorded);
/// - distinguishes branch pipelines, merged-results synthetic merge commits, and merge trains;
/// - classifies runner/scheduler/timeout `failure_reason` as `InfrastructureFailure`;
/// - preserves `allow_failure` (never letting an allowed failure pass quietly) and `web_url`.
#[must_use]
pub fn normalize_gitlab_jobs(
    norm: &NormalizeContext<'_>,
    pipelines: &[GitlabPipeline],
    jobs: &[GitlabJob],
    now: Timestamp,
) -> Vec<CiCheckRun> {
    let ctx = GitlabNormContext {
        provider_instance: norm.provider_instance,
        repository: norm.repository,
        pipelines,
        pipeline_by_id: pipelines.iter().map(|p| (p.id, p)).collect(),
        snapshot: norm.snapshot,
        mirror: norm.mirror,
        config_sha256: norm
            .config_hashes
            .get(".gitlab-ci.yml")
            .cloned()
            .or_else(|| norm.config_hashes.get(AGGREGATE_CI_CONFIG_KEY).cloned()),
        expectations: norm.expectations,
        now,
    };
    let mut by_name: BTreeMap<&str, Vec<&GitlabJob>> = BTreeMap::new();
    for job in jobs {
        by_name.entry(job.name.as_str()).or_default().push(job);
    }

    by_name
        .into_iter()
        .filter_map(|(name, group)| normalize_gitlab_job_group(&ctx, name, group))
        .collect()
}
