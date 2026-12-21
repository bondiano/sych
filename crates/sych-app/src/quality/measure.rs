//! `sych eval measure`: every case of a labelled suite is reviewed with a
//! real model profile through the ordinary review path and its durable ledger, so the run,
//! day and month budgets hold across the whole suite. A finding matches a label when one of
//! its anchors overlaps a labelled evidence location — a proxy for meaning; `eval judge`
//! rescores the report by the owner's judgments. The numbers are measurements; acceptance
//! criteria are the owner's.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;
use std::{fs, str};

use serde::Serialize;
use sych_core::analysis::Discovered;
use sych_core::broker::EvidencePacket;
use sych_core::config::{ServerConfig, parse_yaml};
use sych_core::{Candidate, ReviewResult, canonical_sha256, sha256};
use tempfile::TempDir;

use super::replay::frozen;
use super::score::{RunReport, Totals, candidate_remarks, remarks, score};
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
    pub config: &'a Path,
    pub models: &'a ModelSelection,
    /// Case ids to run; all when empty.
    pub cases: &'a [String],
    pub runs: u32,
    /// `A`, `B` or `C`.
    pub variant: &'static str,
    /// Off for baselines A and B; on is variant C, the default pipeline.
    pub risk_audit: bool,
    /// Off only for baseline A: its unverified candidates are scored as findings.
    pub verify: bool,
    pub semantic: Switch,
    /// An earlier report whose runs are verified again on their stored discoveries.
    pub replay: Option<&'a Path>,
    pub output: Option<&'a Path>,
}

#[derive(Serialize)]
struct Report {
    suite: String,
    models: String,
    /// `B` without the high-risk search, `C` with it.
    variant: &'static str,
    semantic: bool,
    runs_per_case: u32,
    panel_size: usize,
    /// The report whose discoveries were verified again: only candidate and finding numbers
    /// mean anything then, since nothing was assessed.
    #[serde(skip_serializing_if = "Option::is_none")]
    replay_of: Option<String>,
    /// SHA-256 of the `--config` file: reports compare under the same config.
    config_sha256: String,
    /// Canonical SHA-256 of `budgets` in `--config`: lets matched-budget reports across
    /// different model panels compare side by side.
    #[serde(skip_serializing_if = "Option::is_none")]
    budget_sha256: Option<String>,
    skipped: Vec<String>,
    totals: Totals,
    /// Offline voting-threshold sweep (`k = 1..=panel_size`) over the frozen pre-filter
    /// discovery candidate pools, including true findings lost at each threshold.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    voting_thresholds: Vec<ThresholdMetrics>,
    /// The rates of each run index over the suite: how much a rerun moves them.
    spread: Spread,
    by_language: BTreeMap<String, Totals>,
    runs: Vec<RunReport>,
}

fn review_case(
    case: &QualityCase,
    repos: &BTreeMap<String, PathBuf>,
    args: &MeasureArguments<'_>,
    replay: Option<Vec<Discovered>>,
) -> Result<Option<Reviewed>, String> {
    let dir = TempDir::new().map_err(|e| e.to_string())?;
    let Some(comparison) = materialize(case, repos, dir.path())? else {
        return Ok(None);
    };
    let ci = super::ci::write(case.ci.as_ref(), &comparison)?;
    let review = review::Request {
        config: Some(args.config.to_path_buf()),
        semantic: args.semantic,
        ci_facts: ci.reports.clone(),
        ci_manifest: ci.manifest.clone(),
        verify: args.verify,
        checks: case
            .execution
            .as_ref()
            .map_or_else(Vec::new, |x| x.checks.clone()),
        execution: case.execution.as_ref().map(super::CaseExecution::config),
        replay,
        risk_audit: args.risk_audit,
        ..review::Request::new(comparison, Some(args.models.clone()))
    };
    let started = Instant::now();
    // The configured store: its ledger keeps the money caps across the whole suite.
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
                duration_ms,
            })
        })
        .map_err(|e| format!("{e:#}"))
}

/// One reviewed case with what the scorer needs besides the result.
struct Reviewed {
    result: ReviewResult,
    candidates: Vec<Candidate>,
    packets: Vec<EvidencePacket>,
    /// Indexes into `packets` a finished general discovery (not a risk audit) searched.
    searched: Vec<usize>,
    /// Pre-filter discovery output per slot/batch for offline voting-threshold sweeps.
    discovered: Vec<Discovered>,
    panel_size: usize,
    duration_ms: u64,
}

/// A review to run: each new one, or each run of the earlier report with what it discovered.
type Job<'c> = (&'c QualityCase, u32, Option<Vec<Discovered>>);

/// The reviews to run, and the earlier report's runs whose case this suite does not select.
fn jobs<'c>(
    args: &MeasureArguments<'_>,
    cases: &'c [QualityCase],
    config_sha256: &str,
    budget_sha256: Option<&str>,
) -> anyhow::Result<(Vec<Job<'c>>, Vec<String>)> {
    let Some(report) = args.replay else {
        let fresh = cases
            .iter()
            .flat_map(|c| (1..=args.runs).map(move |run| (c, run, None)));
        return Ok((fresh.collect(), Vec::new()));
    };
    let mut jobs = Vec::new();
    let (stored, mut unselected) = frozen(report, args.config, config_sha256, budget_sha256)?;
    for f in stored {
        match cases.iter().find(|c| c.id == f.id) {
            Some(case) => jobs.push((case, f.run, Some(f.discovered))),
            None => unselected.push(format!(
                "{} run {}: not a selected case of this suite",
                f.id, f.run
            )),
        }
    }
    Ok((jobs, unselected))
}

fn config_digests(path: &Path) -> Result<(String, Option<String>), Failure> {
    let config_bytes =
        fs::read(path).map_err(|e| Failure::invalid(format!("{}: {e}", path.display())))?;
    let config_sha256 = sha256(&config_bytes).to_string();
    let budget_sha256 = str::from_utf8(&config_bytes)
        .ok()
        .and_then(|text| parse_yaml::<ServerConfig>(&path.display().to_string(), text).ok())
        .and_then(|server| canonical_sha256(&server.budgets).ok())
        .map(|digest| digest.to_string());
    Ok((config_sha256, budget_sha256))
}

fn new_report(
    args: &MeasureArguments<'_>,
    config_sha256: String,
    budget_sha256: Option<String>,
) -> Report {
    Report {
        suite: args.suite.display().to_string(),
        models: match args.models {
            ModelSelection::Profile(name) => name.clone(),
            ModelSelection::Roles => "roles".into(),
            ModelSelection::Fake => "fake".into(),
        },
        variant: args.variant,
        semantic: args.semantic == Switch::On,
        runs_per_case: args.runs,
        panel_size: 1,
        replay_of: args.replay.map(|p| p.display().to_string()),
        config_sha256,
        budget_sha256,
        skipped: Vec::new(),
        totals: Totals::default(),
        voting_thresholds: Vec::new(),
        spread: Spread::default(),
        by_language: BTreeMap::new(),
        runs: Vec::new(),
    }
}

pub fn measure(args: &MeasureArguments<'_>) -> anyhow::Result<ExitCode> {
    if args.models == &ModelSelection::Fake {
        return Err(Failure::invalid(
            "eval measure needs a real model profile; the fake adapter proves only the harness",
        )
        .into());
    }

    if args.replay.is_some() && !args.verify {
        return Err(Failure::invalid("--replay verifies again; baseline A has no verifier").into());
    }

    let repos = repo_paths(args.repos)?;
    let mut cases = Vec::new();
    for (path, case) in read_cases(args.suite).map_err(Failure::invalid)? {
        let case = case.map_err(|e| Failure::invalid(format!("{}: {e}", path.display())))?;
        if args.cases.is_empty() || args.cases.contains(&case.id) {
            cases.push(case);
        }
    }
    let (config_sha256, budget_sha256) = config_digests(args.config)?;
    let mut report = new_report(args, config_sha256, budget_sha256);
    let (jobs, unselected) = jobs(
        args,
        &cases,
        &report.config_sha256,
        report.budget_sha256.as_deref(),
    )?;
    report.skipped.extend(unselected);
    let runs = jobs.iter().map(|j| j.1).max().unwrap_or(args.runs);
    report.runs_per_case = runs;
    let mut per_run: Vec<Totals> = (0..runs).map(|_| Totals::default()).collect();
    let mut sweep = VotingSweep::new();
    let mut has_measured_run = false;
    let mut skipped: Vec<&str> = Vec::new();
    for (case, run, replay) in jobs {
        if skipped.contains(&case.id.as_str()) {
            continue;
        }

        let (error, measured) = match review_case(case, &repos, args, replay) {
            Ok(Some(r)) => {
                let (remarks, candidates) = if args.verify {
                    (remarks(&r.result), candidate_remarks(&r.candidates))
                } else {
                    (candidate_remarks(&r.candidates), Vec::new())
                };
                let shown = Shown::of(&r.packets, &r.searched);
                let mut measured = score(case, &r.result, &remarks, &candidates, &shown);
                measured.duration_ms = r.duration_ms;
                report.panel_size = report.panel_size.max(r.panel_size);
                sweep.add_run(case, &r.discovered, &r.result, r.panel_size);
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

    emit_json(&report, args.output)?;
    Ok(ExitCode::SUCCESS)
}
