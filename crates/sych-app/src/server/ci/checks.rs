//! Helper validation, artifact/attempt selection, and GitHub Check Run collection for server CI.

use std::collections::BTreeMap;

use sych_adapters::ci::archive::{self, Limits};
use sych_adapters::ci::normalize::{
    NormalizeContext, combined_config_hash, is_github_infra_conclusion, normalize_github_check_runs,
};
use sych_adapters::github::{Artifact, Job};
use sych_core::config::{CiCheckSelector, CiReportSelector, ExpectedCheck};
use sych_core::{
    CiBindingKind, CiCheckRun, CiConfigExpectation, CiFacts, CiGap, CiManifest, CiMismatchReason,
    Sha256Digest, SourceSnapshot, evaluate_facts_expectation, sha256,
};

use super::{Head, gap};

pub(super) fn check_job_status(id: &str, job: &Job, job_link: &str) -> Result<(), CiGap> {
    match (job.status.as_str(), job.conclusion.as_deref()) {
        ("completed", Some("skipped")) => Err(gap(
            id,
            "CI_JOB_SKIPPED",
            format!("job {}{job_link}", job.id),
        )),
        ("completed", Some("cancelled")) => Err(gap(
            id,
            "CI_JOB_CANCELLED",
            format!("job {}{job_link}", job.id),
        )),
        ("completed", Some(c)) if is_github_infra_conclusion(c) => Err(gap(
            id,
            "CI_INFRA_FAILURE",
            format!(
                "job {} ended with infrastructure failure `{c}`{job_link}",
                job.id
            ),
        )),
        ("completed", _) => Ok(()),
        (status, _) => Err(gap(
            id,
            "CI_JOB_INCOMPLETE",
            format!("job {} is {status}{job_link}", job.id),
        )),
    }
}

pub(super) fn binding_gaps(
    id: &str,
    kind: CiBindingKind,
    stale_merge: bool,
    target: Option<&str>,
    expected_target_tip: &str,
    job_url: Option<&str>,
) -> Vec<CiGap> {
    let mut gaps = Vec::new();
    let job_suffix = job_url.map(|u| format!(" (job={u})")).unwrap_or_default();
    if kind == CiBindingKind::Unverified {
        gaps.push(gap(
            id,
            "CI_BINDING_UNVERIFIED",
            format!("the tested checkout is not proven to be the head or its merge{job_suffix}"),
        ));
    } else if stale_merge {
        gaps.push(gap(
            id,
            "CI_STALE_MERGE_RESULT",
            format!(
                "synthetic merge commit tested target {} instead of reviewed target_tip {expected_target_tip}{job_suffix}",
                target.unwrap_or("?"),
            ),
        ));
    }

    gaps
}

pub(super) fn extract_report_and_manifest(
    id: &str,
    artifact_id: u64,
    zip: &[u8],
    selector: &CiReportSelector,
) -> Result<(String, Option<(CiManifest, String)>), CiGap> {
    let entry = |path: &str| match archive::read_entry(zip, path, Limits::default()) {
        Ok(Some(bytes)) => String::from_utf8(bytes)
            .map_err(|_| gap(id, "CI_REPORT_MALFORMED", format!("{path} is not UTF-8"))),
        Ok(None) => Err(gap(
            id,
            "CI_REPORT_MISSING",
            format!("`{path}` is not in artifact {artifact_id}"),
        )),
        Err(e) => Err(gap(id, "CI_ARCHIVE_REJECTED", e.to_string())),
    };
    let text = entry(&selector.path)?;
    // No manifest leaves the checkout unproven; a broken one is not read as one.
    let checkout = match selector.checkout_manifest.as_deref().map(entry) {
        Some(Ok(raw)) => {
            let manifest: CiManifest = serde_json::from_str(&raw)
                .map_err(|e| gap(id, "CI_REPORT_MALFORMED", format!("checkout manifest: {e}")))?;
            Some((manifest, sha256(raw.as_bytes()).to_string()))
        }
        Some(Err(g)) if g.code == "CI_REPORT_MISSING" => None,
        Some(Err(g)) => return Err(g),
        None => None,
    };
    Ok((text, checkout))
}

pub(super) fn apply_selector_expectations(
    id: &str,
    expectation: &CiConfigExpectation,
    snapshot: &SourceSnapshot,
    job_url: Option<&str>,
    facts: &mut CiFacts,
    gaps: &mut Vec<CiGap>,
) {
    let job_suffix = job_url.map(|u| format!(" (job={u})")).unwrap_or_default();
    for reason in evaluate_facts_expectation(facts, snapshot, expectation) {
        if matches!(
            reason,
            CiMismatchReason::EnvironmentMismatch | CiMismatchReason::CommandConfigMismatch
        ) {
            gaps.push(gap(
                id,
                reason.gap_code(),
                format!("{}{job_suffix}", reason.detail()),
            ));
            facts
                .limitations
                .push(format!("{}: {}", reason.gap_code(), reason.detail()));
        }
    }
}

/// Selects the matching artifact belonging to the selected attempt: prefers artifacts created at
/// or after `job.started_at`, breaking ties by highest artifact ID so an earlier attempt's
/// artifact cannot mask a retried attempt's upload.
pub(super) fn select_attempt_artifact(
    artifacts: Vec<Artifact>,
    name: &str,
    job_started_at: Option<&str>,
) -> Option<Artifact> {
    let mut matching: Vec<Artifact> = artifacts.into_iter().filter(|a| a.name == name).collect();
    if matching.is_empty() {
        return None;
    }

    if let Some(started) = job_started_at {
        let mut from_attempt: Vec<Artifact> = matching
            .iter()
            .filter(|a| a.created_at.as_deref().is_some_and(|c| c >= started))
            .cloned()
            .collect();
        if !from_attempt.is_empty() {
            from_attempt.sort_by_key(|a| a.id);
            return from_attempt.pop();
        }
    }

    matching.sort_by_key(|a| a.id);
    matching.pop()
}

pub(super) fn selector_expectation(
    id: &str,
    selector: &CiReportSelector,
    config_sha256: Option<Sha256Digest>,
) -> CiConfigExpectation {
    CiConfigExpectation {
        name: id.to_owned(),
        workflow: Some(selector.workflow.clone()),
        stage: None,
        toolchain: selector.expected_toolchain.clone(),
        target: selector.expected_target.clone(),
        environment: selector.expected_environment.clone(),
        command: selector.command.clone(),
        features: selector.expected_features.clone(),
        config_sha256,
        require_artifact: false,
    }
}

fn check_expectations(
    expected_checks: &[ExpectedCheck],
    ci_checks: &[CiCheckSelector],
    config_hashes: &BTreeMap<String, Sha256Digest>,
) -> Vec<CiConfigExpectation> {
    let mut out = Vec::new();
    for check in expected_checks {
        let server_sel = ci_checks.iter().find(|s| s.check_name == check.name);
        let mut files = check.config_files.clone();
        if let Some(sel) = server_sel {
            files.extend(sel.config_files.iter().cloned());
        }

        let config_sha256 = combined_config_hash(config_hashes, check.workflow.as_deref(), &files);
        out.push(CiConfigExpectation {
            name: check.name.clone(),
            workflow: check.workflow.clone(),
            stage: check.stage.clone(),
            toolchain: check.toolchain.clone(),
            target: check.target.clone(),
            environment: check.environment.clone(),
            command: check.command.clone(),
            features: check.features.clone(),
            config_sha256,
            require_artifact: check.require_artifact,
        });
    }
    for sel in ci_checks {
        if out.iter().any(|e| e.name == sel.check_name) {
            continue;
        }

        let config_sha256 = combined_config_hash(config_hashes, None, &sel.config_files);
        out.push(CiConfigExpectation {
            name: sel.check_name.clone(),
            workflow: sel.app_slug.clone(),
            config_sha256,
            ..CiConfigExpectation::default()
        });
    }
    out
}

impl Head<'_> {
    pub(super) async fn collect_github_checks(
        &self,
        expected_checks: &[ExpectedCheck],
        config_hashes: &BTreeMap<String, Sha256Digest>,
    ) -> (Vec<CiCheckRun>, Vec<CiGap>) {
        let raw = match self
            .conn
            .gh
            .commit_check_runs(self.repo, self.sha, self.token)
            .await
        {
            Ok(runs) => runs,
            Err(err) => {
                let gaps = expected_checks
                    .iter()
                    .map(|c| gap(&c.name, "CI_UNAVAILABLE", err.to_string()))
                    .collect();
                return (Vec::new(), gaps);
            }
        };

        let expectations =
            check_expectations(expected_checks, &self.conn.config.ci_checks, config_hashes);
        let filtered: Vec<_> = if expectations.is_empty() {
            raw
        } else {
            raw.into_iter()
                .filter(|r| {
                    let wanted = expectations.iter().any(|e| e.name == r.name);
                    if !wanted {
                        return false;
                    }

                    self.conn
                        .config
                        .ci_checks
                        .iter()
                        .find(|s| s.check_name == r.name)
                        .and_then(|s| s.app_slug.as_deref())
                        .is_none_or(|slug| {
                            r.app.as_ref().and_then(|a| a.slug.as_deref()) == Some(slug)
                        })
                })
                .collect()
        };

        let normalized = normalize_github_check_runs(
            &NormalizeContext {
                provider_instance: &self.conn.config.provider_instance,
                repository: self.repo,
                snapshot: &self.snap.snapshot,
                mirror: Some(self.mirror),
                config_hashes,
                expectations: &expectations,
            },
            &filtered,
        );
        let mut gaps = Vec::new();
        for exp in &expectations {
            if !normalized.iter().any(|c| c.name == exp.name) {
                gaps.push(gap(
                    &exp.name,
                    "CI_JOB_MISSING",
                    format!("no GitHub check run `{}` on {}", exp.name, self.sha),
                ));
            }
        }
        for check in &normalized {
            if let Some(g) = check.to_gap() {
                gaps.push(g);
            }
        }
        (normalized, gaps)
    }
}
