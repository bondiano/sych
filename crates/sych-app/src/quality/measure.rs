//! `sych eval measure`: evaluates a labelled quality suite end-to-end or by isolated stage
//! (`discovery`, `verification`, `deduplication`) through the production review pipeline and
//! records versioned boundary inputs, per-defect stage attribution, cost and latency.

mod jobs;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use serde::Serialize;
use sych_core::analysis::Discovered;
use sych_core::broker::EvidencePacket;
use sych_core::eval_quality::{
    EvalStage, EvalStageInput, EvalStageInputPayload, StageSummary, VerificationStageCase,
};
use sych_core::model::{AttemptRecord, TaskFailure};
use sych_core::{Candidate, ReviewResult, SchemaVersion};
use tempfile::TempDir;

use jobs::{
    CaseInput, MeasureJob, build_jobs, config_digests, export_verification_case,
    run_deduplication_stage, run_expectations_stage, run_revision_continuity_stage, suite_digest,
};

use super::score::{Measured, RunReport, Totals, candidate_remarks, remarks, score};
use super::scripted_provider::ScriptedProvider;
use super::stages::{Shown, Spread};
use super::voting::{ThresholdMetrics, VotingSweep};
use super::{QualityCase, materialize, not_given, read_cases, repo_paths};
use crate::args::{ModelSelection, Switch};
use crate::errors::Failure;
use crate::output::emit_json;
use crate::review;

pub struct MeasureArguments<'a> {
    pub suite: &'a Path,
    pub repos: &'a [String],
    pub config: Option<&'a Path>,
    pub models: &'a ModelSelection,
    /// Case ids to run; all when empty.
    pub cases: &'a [String],
    pub runs: u32,
    /// `A`, `B` or `C`.
    pub variant: &'static str,
    /// Off for baselines A and B; on is variant C, the default pipeline.
    pub risk_audit: bool,
    /// Off only for baseline A or `--stage discovery`.
    pub verify: bool,
    pub semantic: Switch,
    /// An earlier report whose runs are verified again on their stored discoveries.
    pub replay: Option<&'a Path>,
    /// Pipeline stage under test (`all`, `discovery`, `verification`, `deduplication`,
    /// `expectations`, `revision-continuity`).
    pub stage: EvalStage,
    /// Standalone versioned stage boundary input (`EvalStageInput` JSON).
    pub stage_input: Option<&'a Path>,
    /// Export discovered candidates as a versioned `Verification` `EvalStageInput` JSON file.
    pub export_stage_inputs: Option<&'a Path>,
    /// Deterministic file-backed `ModelProvider` script for zero-credential PR CI runs.
    pub provider_script: Option<&'a Path>,
    /// Optional git revision SHA recorded in the report metadata.
    pub revision: Option<&'a str>,
    /// Optional cumulative suite spending cap in micro-USD; stops before exceeding it.
    pub spend_cap_micro_usd: Option<u64>,
    pub output: Option<&'a Path>,
}

#[derive(Serialize)]
pub(super) struct Report {
    schema_version: SchemaVersion,
    suite: String,
    stage: EvalStage,
    models: String,
    variant: &'static str,
    semantic: bool,
    runs_per_case: u32,
    panel_size: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    replay_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stage_input: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    suite_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    config_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    budget_sha256: Option<String>,
    skipped: Vec<String>,
    summary: StageSummary,
    totals: Totals,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    voting_thresholds: Vec<ThresholdMetrics>,
    spread: Spread,
    by_language: BTreeMap<String, Totals>,
    runs: Vec<RunReport>,
}

struct Reviewed {
    result: ReviewResult,
    candidates: Vec<Candidate>,
    packets: Vec<EvidencePacket>,
    searched: Vec<usize>,
    discovered: Vec<Discovered>,
    panel_size: usize,
    attempts: Vec<AttemptRecord>,
    duration_ms: u64,
}

fn is_discovery_attempt(attempt: &AttemptRecord) -> bool {
    matches!(
        attempt.schema_name.as_str(),
        "discovery" | "review" | "risk_audit" | "discovery_expansion" | "business_invariant"
    )
}

fn is_verifier_attempt(attempt: &AttemptRecord) -> bool {
    attempt.schema_name == "candidate_verdicts"
}

fn is_provider_error(attempt: &AttemptRecord) -> bool {
    matches!(attempt.failure, Some(TaskFailure::Provider { .. }))
}

fn review_case(
    case: &QualityCase,
    repos: &BTreeMap<String, PathBuf>,
    args: &MeasureArguments<'_>,
    input: CaseInput,
    scripted: Option<&Arc<ScriptedProvider>>,
    verify: bool,
) -> Result<Option<Reviewed>, String> {
    if let Some(provider) = scripted {
        provider.reset_case();
    }

    let dir = TempDir::new().map_err(|e| e.to_string())?;
    let Some(comparison) = materialize(case, repos, dir.path())? else {
        return Ok(None);
    };
    let ci = super::ci::write(case.ci.as_ref(), &comparison)?;
    let (replay, verification_stage_case) = match input {
        CaseInput::Fresh => (None, None),
        CaseInput::Replay(d) => (Some(d), None),
        CaseInput::VerificationStage(v) => (None, Some(v)),
    };
    let review = review::Request {
        config: args.config.map(Path::to_path_buf),
        semantic: args.semantic,
        ci_facts: ci.reports.clone(),
        ci_manifest: ci.manifest.clone(),
        verify,
        checks: case
            .execution
            .as_ref()
            .map_or_else(Vec::new, |x| x.checks.clone()),
        execution: case.execution.as_ref().map(super::CaseExecution::config),
        replay,
        verification_stage_case,
        scripted_provider: scripted.cloned(),
        risk_audit: args.risk_audit && args.stage != EvalStage::Verification,
        ..review::Request::new(comparison, Some(args.models.clone()))
    };
    let started = Instant::now();
    review::run_with_candidates(&review, None)
        .map(|outcome| {
            let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            Some(Reviewed {
                result: outcome.report.review_result,
                candidates: outcome.candidates,
                packets: outcome.report.context_packets,
                searched: outcome.searched,
                discovered: outcome.discovered,
                panel_size: outcome.panel_size,
                attempts: outcome.attempts,
                duration_ms,
            })
        })
        .map_err(|e| format!("{e:#}"))
}

fn new_report(
    args: &MeasureArguments<'_>,
    suite_sha256: Option<String>,
    config_sha256: Option<String>,
    budget_sha256: Option<String>,
    models_label: String,
) -> Report {
    Report {
        schema_version: SchemaVersion,
        suite: args.suite.display().to_string(),
        stage: args.stage,
        models: models_label,
        variant: args.variant,
        semantic: args.semantic == Switch::On,
        runs_per_case: args.runs,
        panel_size: 1,
        replay_of: args.replay.map(|p| p.display().to_string()),
        stage_input: args.stage_input.map(|p| p.display().to_string()),
        revision: args.revision.map(str::to_owned),
        suite_sha256,
        config_sha256,
        budget_sha256,
        skipped: Vec::new(),
        summary: StageSummary {
            stage: args.stage,
            ..StageSummary::default()
        },
        totals: Totals::default(),
        voting_thresholds: Vec::new(),
        spread: Spread::default(),
        by_language: BTreeMap::new(),
        runs: Vec::new(),
    }
}

fn score_reviewed(case: &QualityCase, r: &Reviewed, effective_verify: bool) -> Measured {
    let (remarks, candidates) = if effective_verify {
        (remarks(&r.result), candidate_remarks(&r.candidates))
    } else {
        (candidate_remarks(&r.candidates), Vec::new())
    };
    let shown = Shown::of(&r.packets, &r.searched);
    let mut measured = score(case, &r.result, &remarks, &candidates, &shown);
    measured.duration_ms = r.duration_ms;
    measured.discovery_attempts = u32::try_from(
        r.attempts
            .iter()
            .filter(|a| is_discovery_attempt(a))
            .count(),
    )
    .unwrap_or(u32::MAX);
    measured.verifier_attempts =
        u32::try_from(r.attempts.iter().filter(|a| is_verifier_attempt(a)).count())
            .unwrap_or(u32::MAX);
    measured.provider_errors =
        u32::try_from(r.attempts.iter().filter(|a| is_provider_error(a)).count())
            .unwrap_or(u32::MAX);
    measured
}

fn run_jobs(
    args: &MeasureArguments<'_>,
    repos: &BTreeMap<String, PathBuf>,
    scripted: Option<&Arc<ScriptedProvider>>,
    effective_verify: bool,
    jobs: Vec<MeasureJob<'_>>,
    report: &mut Report,
) -> Vec<VerificationStageCase> {
    let runs = jobs.iter().map(|j| j.1).max().unwrap_or(args.runs).max(1);
    report.runs_per_case = runs;
    let mut per_run: Vec<Totals> = (0..runs).map(|_| Totals::default()).collect();
    let mut sweep = VotingSweep::new();
    let mut has_measured_run = false;
    let mut skipped: Vec<&str> = Vec::new();
    let mut exported_cases: Vec<VerificationStageCase> = Vec::new();
    let mut cumulative_cost_micro_usd: u64 = 0;

    for (case, run, input) in jobs {
        if skipped.contains(&case.id.as_str()) {
            continue;
        }

        if let Some(cap) = args.spend_cap_micro_usd
            && cumulative_cost_micro_usd >= cap
        {
            report.skipped.push(format!(
                "{} run {}: spend cap reached ({cumulative_cost_micro_usd} >= {cap} micro-USD)",
                case.id, run
            ));
            continue;
        }

        let (error, measured) =
            match review_case(case, repos, args, input, scripted, effective_verify) {
                Ok(Some(r)) => {
                    let measured = score_reviewed(case, &r, effective_verify);
                    cumulative_cost_micro_usd =
                        cumulative_cost_micro_usd.saturating_add(measured.cost_known_micro_usd);
                    report.panel_size = report.panel_size.max(r.panel_size);
                    sweep.add_run(case, &r.discovered, &r.result, r.panel_size);
                    if args.export_stage_inputs.is_some() && run == 1 {
                        exported_cases.push(export_verification_case(case, &r.discovered));
                    }

                    has_measured_run = true;
                    (None, Some(measured))
                }
                Ok(None) => {
                    report
                        .skipped
                        .push(format!("{}: {}", case.id, not_given(case)));
                    skipped.push(&case.id);
                    continue;
                }
                Err(err) => (Some(err), None),
            };
        let run = RunReport {
            id: case.id.clone(),
            language: case.language.clone(),
            variant: case.variant,
            run,
            error,
            measured,
        };
        tracing::info!(case = %run.id, run = run.run, error = ?run.error, "case reviewed");
        report.totals.add(&run);
        per_run[(run.run - 1) as usize].add(&run);
        report
            .by_language
            .entry(case.language.clone())
            .or_default()
            .add(&run);
        report.runs.push(run);
    }

    report.totals.finish();
    per_run.iter_mut().for_each(Totals::finish);
    report.spread = Spread::of(&per_run);
    report.by_language.values_mut().for_each(Totals::finish);
    if has_measured_run {
        report.voting_thresholds = sweep.finish();
    }

    let missing = u32::try_from(report.skipped.len()).unwrap_or(u32::MAX);
    report.summary = report.totals.to_stage_summary(args.stage, missing);
    exported_cases
}

pub fn measure(args: &MeasureArguments<'_>) -> anyhow::Result<ExitCode> {
    if args.stage == EvalStage::Deduplication {
        return run_deduplication_stage(args);
    }

    if args.stage == EvalStage::Expectations {
        return run_expectations_stage(args);
    }

    if args.stage == EvalStage::RevisionContinuity {
        if args.replay.is_some() {
            return Err(Failure::invalid(
                "--replay is not used by --stage revision-continuity; its cases come from --stage-input",
            )
            .into());
        }

        return run_revision_continuity_stage(args);
    }

    let scripted = args
        .provider_script
        .map(ScriptedProvider::from_file)
        .transpose()?
        .map(Arc::new);
    if scripted.is_none() && args.models == &ModelSelection::Fake {
        return Err(Failure::invalid(
            "eval measure needs a real model profile or --provider-script; the fake adapter proves only the harness",
        )
        .into());
    }

    let config_path = args.config.ok_or_else(|| {
        Failure::invalid("eval measure requires --config except for --stage deduplication")
    })?;
    let effective_verify = match args.stage {
        EvalStage::Discovery => false,
        EvalStage::Verification => true,
        EvalStage::All => args.verify,
        EvalStage::Deduplication | EvalStage::Expectations | EvalStage::RevisionContinuity => {
            unreachable!()
        }
    };
    if args.replay.is_some() && !effective_verify {
        return Err(Failure::invalid(
            "--replay verifies again; discovery-only / baseline A has no verifier",
        )
        .into());
    }

    if args.stage == EvalStage::Verification && args.replay.is_none() && args.stage_input.is_none()
    {
        return Err(Failure::invalid(
            "--stage verification requires --stage-input <PATH> or --replay <REPORT>",
        )
        .into());
    }

    let repos = repo_paths(args.repos)?;
    let mut cases = Vec::new();
    let mut case_paths = Vec::new();
    for (path, case) in read_cases(args.suite).map_err(Failure::invalid)? {
        let case = case.map_err(|e| Failure::invalid(format!("{}: {e}", path.display())))?;
        if args.cases.is_empty() || args.cases.contains(&case.id) {
            case_paths.push((path, case.id.clone()));
            cases.push(case);
        }
    }
    let (config_sha256, budget_sha256) = config_digests(Some(config_path))?;
    let models_label = match (&scripted, args.models) {
        (Some(p), _) => format!("scripted:{}", p.model_name()),
        (None, ModelSelection::Profile(name)) => name.clone(),
        (None, ModelSelection::Roles) => "roles".into(),
        (None, ModelSelection::Fake) => "fake".into(),
    };
    let mut report = new_report(
        args,
        Some(suite_digest(&case_paths)),
        config_sha256,
        budget_sha256,
        models_label,
    );
    let (jobs, unselected) = build_jobs(args, config_path, &cases, &mut report)?;
    report.skipped.extend(unselected);
    let exported_cases = run_jobs(
        args,
        &repos,
        scripted.as_ref(),
        effective_verify,
        jobs,
        &mut report,
    );

    if let Some(export_path) = args.export_stage_inputs {
        let exported = EvalStageInput {
            schema_version: SchemaVersion,
            suite: args.suite.display().to_string(),
            payload: EvalStageInputPayload::Verification {
                cases: exported_cases,
            },
        };
        emit_json(&exported, Some(export_path))?;
    }

    emit_json(&report, args.output)?;
    Ok(ExitCode::SUCCESS)
}
