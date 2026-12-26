//! Expected CI reports and normalized check runs of a server run: trusted selectors name the
//! exact workflow, event, job, artifact and path (or check run name); reports are read by
//! provider ids for the exact head, bound by a checkout manifest (with strict `target_tip`
//! verification on synthetic merge commits), retries resolve to the latest attempt and matching
//! artifact, infrastructure failures become `CI_INFRA_FAILURE`, and anything missing or unmatched
//! becomes a concrete gap (`UNKNOWN`).

mod checks;

use std::collections::BTreeMap;
use std::iter;
use std::path::Path;
use std::time::Duration;

use sych_adapters::ci::import_as;
use sych_adapters::ci::normalize::{
    CommitBinding, combined_config_hash, snapshot_ci_config_hashes, verify_commit_binding,
};
use sych_adapters::git::{LocalSnapshot, fetch_commits};
use sych_adapters::github::{self, Artifact, Job, Secret, WorkflowRun};
use sych_core::config::{CiReportSelector, ExpectedCheck, ExpectedReport, ReportFormat};
use sych_core::scm::ScmError;
use sych_core::{
    CiBindingKind, CiCheckRun, CiFacts, CiFormat, CiGap, CiManifest, CiOrigin, CiProvider,
    Sha256Digest, safe_http_url, sha256,
};

use super::engine::Conn;
use checks::{
    apply_selector_expectations, binding_gaps, check_job_status, extract_report_and_manifest,
    select_attempt_artifact, selector_expectation,
};

/// Artifact zips are read whole into memory; larger ones are a gap, not a partial read.
const MAX_ARTIFACT_BYTES: u64 = 64 << 20;
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);

/// Gap codes that may still turn into a report before the evidence deadline.
pub const PENDING: &[&str] = &["CI_JOB_MISSING", "CI_JOB_INCOMPLETE"];

#[derive(Default)]
pub struct Collected {
    pub facts: Vec<CiFacts>,
    pub checks: Vec<CiCheckRun>,
    pub gaps: Vec<CiGap>,
}

impl Collected {
    pub fn pending(&self) -> bool {
        self.gaps.iter().any(|g| PENDING.contains(&g.code.as_str()))
    }
}

fn gap(report: &str, code: &str, detail: impl Into<String>) -> CiGap {
    CiGap {
        report: report.into(),
        code: code.into(),
        detail: detail.into(),
    }
}

/// The parser of a declared format.
const fn format(f: ReportFormat) -> CiFormat {
    match f {
        ReportFormat::CargoJson => CiFormat::CargoJson,
        ReportFormat::Junit => CiFormat::Junit,
        ReportFormat::Sarif => CiFormat::Sarif,
        ReportFormat::GitlabCodeQuality => CiFormat::GitlabCodeQuality,
        ReportFormat::Lcov => CiFormat::Lcov,
        ReportFormat::Cobertura => CiFormat::Cobertura,
        ReportFormat::SychManifest => CiFormat::SychManifest,
        ReportFormat::GoTestJson => CiFormat::GoTestJson,
        ReportFormat::GoCover => CiFormat::GoCover,
        ReportFormat::GoVetJson => CiFormat::GoVetJson,
        ReportFormat::TerraformPlan => CiFormat::TerraformPlan,
        ReportFormat::KubernetesRendered => CiFormat::KubernetesRendered,
        ReportFormat::DbSchemaSnapshot => CiFormat::DbSchemaSnapshot,
        ReportFormat::DbModelManifest => CiFormat::DbModelManifest,
        ReportFormat::RuntimeObservation => CiFormat::RuntimeObservation,
    }
}

/// One head of one repository whose expected reports and checks are collected.
pub struct Head<'a> {
    pub conn: &'a Conn,
    pub repo: &'a str,
    pub sha: &'a str,
    pub token: &'a Secret,
    pub snap: &'a LocalSnapshot,
    pub mirror: &'a Path,
}

/// The exact producer of one report.
struct Located {
    run: WorkflowRun,
    job: Job,
    artifact: Artifact,
    retried_count: u32,
}

struct OriginBinding {
    kind: CiBindingKind,
    target: Option<String>,
    tested: Option<String>,
    job_url: Option<String>,
    config_sha256: Option<Sha256Digest>,
}

impl Head<'_> {
    /// Collects every expected artifact report plus normalized GitHub check runs when configured.
    pub async fn collect_with_checks(
        &self,
        expected: &[ExpectedReport],
        expected_checks: &[ExpectedCheck],
    ) -> Collected {
        let mut extra_paths: Vec<String> = self
            .conn
            .config
            .ci_reports
            .iter()
            .flat_map(|s| iter::once(s.workflow.clone()).chain(s.config_files.iter().cloned()))
            .chain(
                self.conn
                    .config
                    .ci_checks
                    .iter()
                    .flat_map(|c| c.config_files.iter().cloned()),
            )
            .chain(expected_checks.iter().flat_map(|c| {
                c.workflow
                    .iter()
                    .cloned()
                    .chain(c.config_files.iter().cloned())
            }))
            .collect();
        extra_paths.sort();
        extra_paths.dedup();
        let config_hashes = snapshot_ci_config_hashes(self.snap, &extra_paths);

        let mut out = Collected::default();
        for report in expected {
            let selector = self
                .conn
                .config
                .ci_reports
                .iter()
                .find(|s| s.report == report.id);
            let Some(selector) = selector else {
                out.gaps.push(gap(
                    &report.id,
                    "CI_NOT_MAPPED",
                    "no trusted producer is configured",
                ));
                continue;
            };
            let read = match self.locate(&report.id, selector).await {
                Ok(located) => self.read(report, selector, located, &config_hashes).await,
                Err(g) => Err(g),
            };
            match read {
                Ok((facts, gaps)) => {
                    out.facts.push(facts);
                    out.gaps.extend(gaps);
                }
                Err(g) => out.gaps.push(g),
            }
        }

        if !expected_checks.is_empty() || !self.conn.config.ci_checks.is_empty() {
            let (checks, gaps) = self
                .collect_github_checks(expected_checks, &config_hashes)
                .await;
            out.checks = checks;
            out.gaps.extend(gaps);
        }

        out
    }

    /// The selector's latest run/attempt of this head, its job in that attempt and its artifact.
    async fn locate(&self, id: &str, selector: &CiReportSelector) -> Result<Located, CiGap> {
        let (gh, repo) = (&self.conn.gh, self.repo);
        let api = |e: ScmError| gap(id, "CI_UNAVAILABLE", e.to_string());
        let runs = gh.runs_for(repo, self.sha, self.token).await.map_err(api)?;
        let matching: Vec<WorkflowRun> = runs
            .into_iter()
            .filter(|r| {
                r.path == selector.workflow && r.event == selector.event && r.head_sha == self.sha
            })
            .collect();
        let run_retries = u32::try_from(matching.len().saturating_sub(1)).unwrap_or(u32::MAX);
        let run = matching
            .into_iter()
            .max_by_key(|r| (r.id, r.run_attempt))
            .ok_or_else(|| {
                gap(
                    id,
                    "CI_JOB_MISSING",
                    format!("no {} run of {}", selector.event, selector.workflow),
                )
            })?;
        let retried_count = run_retries
            .saturating_add(u32::try_from(run.run_attempt.saturating_sub(1)).unwrap_or(u32::MAX));
        let jobs = gh
            .jobs(repo, run.id, run.run_attempt, self.token)
            .await
            .map_err(api)?;
        let job = jobs
            .into_iter()
            .filter(|j| j.name == selector.job)
            .max_by_key(|j| j.id)
            .ok_or_else(|| {
                gap(
                    id,
                    "CI_JOB_MISSING",
                    format!("run {} has no job `{}`", run.id, selector.job),
                )
            })?;
        let job_link = job
            .html_url
            .as_deref()
            .and_then(safe_http_url)
            .map(|u| format!(" ({u})"))
            .unwrap_or_default();
        check_job_status(id, &job, &job_link)?;

        let artifacts = gh.artifacts(repo, run.id, self.token).await.map_err(api)?;
        let artifact =
            select_attempt_artifact(artifacts, &selector.artifact, job.started_at.as_deref())
                .ok_or_else(|| {
                    gap(
                        id,
                        "CI_ARTIFACT_MISSING",
                        format!("run {} has no `{}`{job_link}", run.id, selector.artifact),
                    )
                })?;
        if artifact.expired {
            return Err(gap(
                id,
                "CI_ARTIFACT_EXPIRED",
                format!("artifact {}{job_link}", artifact.id),
            ));
        }

        Ok(Located {
            run,
            job,
            artifact,
            retried_count,
        })
    }

    /// Downloads the artifact, reads the report and the checkout manifest and binds them.
    async fn read(
        &self,
        report: &ExpectedReport,
        selector: &CiReportSelector,
        Located {
            run,
            job,
            artifact,
            retried_count,
        }: Located,
        config_hashes: &BTreeMap<String, Sha256Digest>,
    ) -> Result<(CiFacts, Vec<CiGap>), CiGap> {
        let id = report.id.as_str();
        let declared = format(report.format);
        let hosts = &self.conn.config.artifact_hosts;
        let zip = self
            .conn
            .gh
            .download_artifact(
                self.repo,
                artifact.id,
                self.token,
                hosts,
                MAX_ARTIFACT_BYTES,
            )
            .await
            .map_err(|e| gap(id, "CI_UNAVAILABLE", e.to_string()))?;
        let (text, checkout) = extract_report_and_manifest(id, artifact.id, &zip, selector)?;
        let tested = checkout.as_ref().map(|(m, _)| {
            m.tested_oid
                .rsplit(':')
                .next()
                .unwrap_or_default()
                .to_owned()
        });
        let job_url = job
            .html_url
            .as_deref()
            .and_then(safe_http_url)
            .or_else(|| run.html_url.as_deref().and_then(safe_http_url))
            .or_else(|| checkout.as_ref().and_then(|(m, _)| m.safe_job_url()));
        let (kind, target, stale_merge) = self.bind(tested.clone()).await;
        let mut gaps = binding_gaps(
            id,
            kind,
            stale_merge,
            target.as_deref(),
            self.snap.snapshot.target_tip.hex(),
            job_url.as_deref(),
        );

        let config_sha256 = combined_config_hash(
            config_hashes,
            Some(&selector.workflow),
            &selector.config_files,
        );
        let origin = self.build_origin(
            selector,
            Located {
                run,
                job,
                artifact,
                retried_count,
            },
            &zip,
            checkout.as_ref(),
            OriginBinding {
                kind,
                target,
                tested,
                job_url: job_url.clone(),
                config_sha256: config_sha256.clone(),
            },
        );
        let manifest = checkout.map(|(m, _)| m);
        let mut facts = import_as(
            self.snap,
            &selector.path,
            &text,
            manifest.as_ref(),
            Some(declared),
            Some(origin),
        )
        .map_err(|e| gap(id, "CI_REPORT_MALFORMED", e.to_string()))?;

        let expectation = selector_expectation(id, selector, config_sha256);
        apply_selector_expectations(
            id,
            &expectation,
            &self.snap.snapshot,
            job_url.as_deref(),
            &mut facts,
            &mut gaps,
        );

        Ok((facts, gaps))
    }

    fn build_origin(
        &self,
        selector: &CiReportSelector,
        located: Located,
        zip: &[u8],
        checkout: Option<&(CiManifest, String)>,
        binding: OriginBinding,
    ) -> CiOrigin {
        let Located {
            run,
            job,
            artifact,
            retried_count,
        } = located;
        let environment_name = checkout
            .and_then(|(m, _)| m.environment.clone())
            .or_else(|| job.runner_name.clone());
        CiOrigin {
            provider_instance: self.conn.config.provider_instance.clone(),
            repository: self.repo.to_owned(),
            workflow: selector.workflow.clone(),
            run_id: run.id,
            run_attempt: run.run_attempt,
            job_id: job.id,
            job_name: job.name,
            event: run.event,
            job_status: job.status,
            job_conclusion: job.conclusion,
            allow_failure: None,
            execution_sha: run.head_sha,
            source_head_sha: self.sha.to_owned(),
            target_tip_sha: binding.target,
            tested_sha: binding.tested,
            binding: binding.kind,
            checkout_manifest_sha256: checkout.map(|(_, d)| d.clone()),
            artifact_id: artifact.id,
            artifact_name: artifact.name,
            artifact_sha256: sha256(zip).to_string(),
            report_path: selector.path.clone(),
            started_at: job.started_at,
            completed_at: job.completed_at,
            provider: Some(CiProvider::Github),
            job_url: binding.job_url,
            failure_reason: None,
            config_sha256: binding.config_sha256,
            environment_name,
            retried_count,
            reused_from: None,
        }
    }

    /// The binding of the tested commit; a merge commit is fetched to read its parents and
    /// checked against both `head` and `target_tip`.
    async fn bind(&self, tested: Option<String>) -> (CiBindingKind, Option<String>, bool) {
        let Some(tested) = tested else {
            return (CiBindingKind::Unverified, None, false);
        };
        let url = format!(
            "{}/{}.git",
            self.conn.config.git_base_url.trim_end_matches('/'),
            self.repo
        );
        let (mirror, token, head, target_tip) = (
            self.mirror.to_owned(),
            self.token.expose().to_owned(),
            self.sha.to_owned(),
            self.snap.snapshot.target_tip.hex().to_owned(),
        );
        super::worker::blocking(move || {
            if tested != head {
                let _ = fetch_commits(
                    &mirror,
                    &url,
                    Some((github::FETCH_USER, &token)),
                    &[&tested],
                    FETCH_TIMEOUT,
                );
            }

            match verify_commit_binding(Some(&mirror), Some(&tested), &head, &target_tip, false) {
                CommitBinding::SourceHead => (CiBindingKind::SourceHead, None, false),
                CommitBinding::MergeResult { target_parent } => {
                    (CiBindingKind::MergeResult, Some(target_parent), false)
                }
                CommitBinding::StaleMergeResult { target_parent } => {
                    (CiBindingKind::MergeResult, Some(target_parent), true)
                }
                CommitBinding::Unverified { .. } => (CiBindingKind::Unverified, None, false),
            }
        })
        .await
        .unwrap_or((CiBindingKind::Unverified, None, false))
    }
}
