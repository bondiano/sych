//! `sych eval compare` and `sych eval calibrate`:
//! compares saved `eval measure` reports with per-stage deltas, lost/gained defect IDs,
//! clean-case false positives, cost, p95 latency and distinct CI gate verdicts. Never calls a model.

mod markdown;
mod verdict;

pub use markdown::render_markdown;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::Deserialize;
use serde_json::Value;
use sych_core::SchemaVersion;
use sych_core::config::parse_yaml;
use sych_core::eval_quality::{
    CaseOutcome, ComparedSide, DefectAttribution, EvalComparisonDocument, EvalStage,
    EvalThresholds, LossStage, ReportMetadata, StageDelta, StageSummary, StageThreshold,
};

use verdict::{VerdictContext, compatibility_errors, exit_for_verdict, resolve_verdict};

use crate::args::CompareFormat;
use crate::errors::Failure;
use crate::output::emit_json;

#[derive(Deserialize)]
pub(super) struct Input {
    pub(super) suite: String,
    #[serde(default)]
    pub(super) stage: EvalStage,
    pub(super) models: String,
    pub(super) variant: String,
    #[serde(default)]
    pub(super) judge: Option<String>,
    #[serde(default)]
    pub(super) revision: Option<String>,
    #[serde(default)]
    pub(super) suite_sha256: Option<String>,
    pub(super) runs_per_case: u32,
    #[serde(default)]
    pub(super) config_sha256: Option<String>,
    #[serde(default)]
    pub(super) budget_sha256: Option<String>,
    #[serde(default)]
    pub(super) skipped: Vec<String>,
    #[serde(default)]
    pub(super) summary: Option<StageSummary>,
    #[serde(default)]
    pub(super) voting_thresholds: Vec<Value>,
    pub(super) totals: Value,
    pub(super) runs: Vec<InputRun>,
}

#[derive(Deserialize)]
pub(super) struct InputRun {
    pub(super) id: String,
    #[serde(default)]
    pub(super) error: Option<String>,
    pub(super) measured: Option<InputMeasured>,
}

#[derive(Deserialize)]
pub(super) struct InputMeasured {
    pub(super) matched_expected: u32,
    pub(super) correctness_findings: u32,
    pub(super) labelled_findings: u32,
    pub(super) unknown_kept: Option<bool>,
    #[serde(default)]
    pub(super) matched_defect_ids: Vec<String>,
    #[serde(default)]
    pub(super) missed_defects: Vec<DefectAttribution>,
    #[serde(default)]
    pub(super) provider_errors: u32,
}

impl InputMeasured {
    const fn outcome(&self) -> CaseOutcome {
        CaseOutcome {
            matched_expected: self.matched_expected,
            correctness_findings: self.correctness_findings,
            labelled_findings: self.labelled_findings,
            unknown_kept: self.unknown_kept,
        }
    }
}

pub struct CompareOptions<'a> {
    pub reports: &'a [PathBuf],
    pub repeat: Option<&'a Path>,
    pub thresholds: Option<&'a Path>,
    pub format: CompareFormat,
    pub markdown_summary: Option<&'a Path>,
    pub output: Option<&'a Path>,
}

fn read_report(path: &Path) -> Result<Input, Failure> {
    let text = fs::read_to_string(path)
        .map_err(|e| Failure::invalid(format!("{}: {e}", path.display())))?;
    serde_json::from_str(&text).map_err(|e| {
        Failure::invalid(format!(
            "{}: not an eval measure report: {e}",
            path.display()
        ))
    })
}

fn read_thresholds(path: &Path) -> Result<EvalThresholds, Failure> {
    let text = fs::read_to_string(path)
        .map_err(|e| Failure::invalid(format!("{}: {e}", path.display())))?;
    parse_yaml(&path.display().to_string(), &text)
        .map_err(|e| Failure::invalid(format!("{}: invalid thresholds: {e}", path.display())))
}

pub(super) fn summary_from_input(input: &Input) -> StageSummary {
    if let Some(summary) = &input.summary {
        return summary.clone();
    }

    let totals = &input.totals;
    let u32_of = |key: &str| {
        totals
            .get(key)
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0)
    };
    let u64_of = |key: &str| totals.get(key).and_then(Value::as_u64);
    let f64_of = |key: &str| totals.get(key).and_then(Value::as_f64);
    let provider_errors = u32_of("provider_errors").max(
        input
            .runs
            .iter()
            .filter_map(|r| r.measured.as_ref().map(|m| m.provider_errors))
            .sum(),
    );
    StageSummary {
        stage: input.stage,
        runs: u32_of("runs"),
        errors: u32_of("errors"),
        provider_errors,
        missing_measurements: u32::try_from(input.skipped.len()).unwrap_or(u32::MAX),
        expected_findings: u32_of("expected_findings"),
        matched_expected: u32_of("matched_expected"),
        recall: f64_of("recall"),
        precision: f64_of("precision"),
        clean_runs: u32_of("clean_runs"),
        clean_false_positive_rate: f64_of("clean_false_positive_rate"),
        clean_false_finding_rate: f64_of("clean_false_finding_rate"),
        discovery_attempts: u32_of("discovery_attempts"),
        verifier_attempts: u32_of("verifier_attempts"),
        duplicate_collapsed: u32_of("duplicate_collapsed"),
        distinct_defects_preserved: u32_of("distinct_defects_preserved"),
        cost_known_micro_usd: u64_of("cost_known_micro_usd").unwrap_or(0),
        unknown_cost_attempts: u32_of("unknown_cost_attempts"),
        latency_ms_p50: u64_of("latency_ms_p50"),
        latency_ms_p95: u64_of("latency_ms_p95"),
    }
}

fn opt_f64_delta(base: Option<f64>, cand: Option<f64>) -> Option<f64> {
    match (base, cand) {
        (Some(b), Some(c)) => Some(c - b),
        _ => None,
    }
}

fn opt_u64_delta(base: Option<u64>, cand: Option<u64>) -> Option<i64> {
    match (base, cand) {
        (Some(b), Some(c)) => i64::try_from(c)
            .ok()
            .zip(i64::try_from(b).ok())
            .map(|(c, b)| c.saturating_sub(b)),
        _ => None,
    }
}

fn compute_delta(base: &StageSummary, cand: &StageSummary) -> StageDelta {
    let cost_delta = i64::try_from(cand.cost_known_micro_usd)
        .unwrap_or(i64::MAX)
        .saturating_sub(i64::try_from(base.cost_known_micro_usd).unwrap_or(i64::MAX));
    StageDelta {
        stage: cand.stage,
        recall_delta: opt_f64_delta(base.recall, cand.recall),
        precision_delta: opt_f64_delta(base.precision, cand.precision),
        clean_false_positive_rate_delta: opt_f64_delta(
            base.clean_false_positive_rate,
            cand.clean_false_positive_rate,
        ),
        clean_false_finding_rate_delta: opt_f64_delta(
            base.clean_false_finding_rate,
            cand.clean_false_finding_rate,
        ),
        cost_known_micro_usd_delta: cost_delta,
        latency_ms_p95_delta: opt_u64_delta(base.latency_ms_p95, cand.latency_ms_p95),
        baseline_recall: base.recall,
        candidate_recall: cand.recall,
        baseline_clean_false_positive_rate: base.clean_false_positive_rate,
        candidate_clean_false_positive_rate: cand.clean_false_positive_rate,
        baseline_cost_known_micro_usd: base.cost_known_micro_usd,
        candidate_cost_known_micro_usd: cand.cost_known_micro_usd,
        baseline_latency_ms_p95: base.latency_ms_p95,
        candidate_latency_ms_p95: cand.latency_ms_p95,
    }
}

type DefectKey = (String, String);
type DefectSets = (BTreeSet<DefectKey>, BTreeMap<DefectKey, DefectAttribution>);
type DifferingMap = BTreeMap<String, Vec<Vec<Option<CaseOutcome>>>>;

fn defect_sets(input: &Input) -> DefectSets {
    let mut matched = BTreeSet::new();
    let mut missed = BTreeMap::new();
    for run in &input.runs {
        let Some(m) = &run.measured else {
            continue;
        };
        for id in &m.matched_defect_ids {
            matched.insert((run.id.clone(), id.clone()));
        }
        for attr in &m.missed_defects {
            missed
                .entry((attr.case_id.clone(), attr.defect_id.clone()))
                .or_insert_with(|| attr.clone());
        }
    }
    (matched, missed)
}

fn diff_defects(base: &Input, cand: &Input) -> (Vec<DefectAttribution>, Vec<DefectAttribution>) {
    let (base_matched, base_missed) = defect_sets(base);
    let (cand_matched, cand_missed) = defect_sets(cand);

    let mut lost = Vec::new();
    for (case_id, defect_id) in &base_matched {
        if !cand_matched.contains(&(case_id.clone(), defect_id.clone())) {
            let attr = cand_missed
                .get(&(case_id.clone(), defect_id.clone()))
                .cloned()
                .unwrap_or_else(|| DefectAttribution {
                    case_id: case_id.clone(),
                    defect_id: defect_id.clone(),
                    stage: LossStage::NotDiscovered,
                    detail: "matched in baseline but missing in candidate".into(),
                });
            lost.push(attr);
        }
    }

    let mut gained = Vec::new();
    for (case_id, defect_id) in &cand_matched {
        if !base_matched.contains(&(case_id.clone(), defect_id.clone())) {
            let prior_stage = base_missed
                .get(&(case_id.clone(), defect_id.clone()))
                .map_or(LossStage::NotDiscovered, |a| a.stage);
            gained.push(DefectAttribution {
                case_id: case_id.clone(),
                defect_id: defect_id.clone(),
                stage: prior_stage,
                detail: "missed in baseline and matched in candidate".into(),
            });
        }
    }

    lost.sort();
    gained.sort();
    (lost, gained)
}

fn collect_sides(
    inputs: Vec<(String, Input)>,
    all_cases: &BTreeSet<String>,
) -> (Vec<ReportMetadata>, Vec<ComparedSide>, DifferingMap) {
    let mut differing: DifferingMap = all_cases
        .iter()
        .map(|id| (id.clone(), inputs.iter().map(|_| Vec::new()).collect()))
        .collect();
    let mut metadata = Vec::with_capacity(inputs.len());
    let mut reports = Vec::with_capacity(inputs.len());

    for (side, (path, input)) in inputs.into_iter().enumerate() {
        let summary = summary_from_input(&input);
        for run in input.runs {
            if let Some(entry) = differing.get_mut(&run.id) {
                entry[side].push(run.measured.map(|m| m.outcome()));
            }
        }
        metadata.push(ReportMetadata {
            report: path.clone(),
            suite: input.suite,
            stage: input.stage,
            variant: input.variant.clone(),
            models: input.models.clone(),
            judge: input.judge.clone(),
            budget_sha256: input.budget_sha256,
            config_sha256: input.config_sha256,
            suite_sha256: input.suite_sha256.clone(),
            revision: input.revision.clone(),
            runs_per_case: input.runs_per_case,
        });
        reports.push(ComparedSide {
            report: path,
            stage: input.stage,
            variant: input.variant,
            models: input.models,
            judge: input.judge,
            revision: input.revision,
            suite_sha256: input.suite_sha256,
            runs_per_case: input.runs_per_case,
            summary,
            totals: input.totals,
            voting_thresholds: input.voting_thresholds,
        });
    }

    differing.retain(|_, sides| {
        let mut runs = sides.iter().flatten();
        let first_run = runs.next();
        runs.any(|r| Some(r) != first_run)
    });
    (metadata, reports, differing)
}

fn build_comparison(
    inputs: Vec<(String, Input)>,
    repeat: Option<(String, Input)>,
    thresholds: Option<&EvalThresholds>,
) -> Result<EvalComparisonDocument, Failure> {
    let reasons = compatibility_errors(&inputs);
    if !reasons.is_empty() && thresholds.is_none() {
        return Err(Failure::invalid(reasons.join("; ")));
    }

    let suite = inputs[0].1.suite.clone();
    let stage = inputs[0].1.stage;

    let mut config_hashes = BTreeSet::new();
    let mut budget_hashes = BTreeSet::new();
    let mut all_have_budget = true;
    let mut all_cases = BTreeSet::new();
    for (_, input) in &inputs {
        config_hashes.insert(input.config_sha256.clone());
        match &input.budget_sha256 {
            Some(h) => {
                budget_hashes.insert(h.clone());
            }
            None => all_have_budget = false,
        }
        for run in &input.runs {
            all_cases.insert(run.id.clone());
        }
    }
    let config_sha256 = match config_hashes.into_iter().collect::<Vec<_>>().as_slice() {
        [Some(hash)] => Some(hash.clone()),
        _ => None,
    };
    let budget_sha256 = (all_have_budget && budget_hashes.len() == 1)
        .then(|| budget_hashes.into_iter().next())
        .flatten();

    let base_summary = summary_from_input(&inputs[0].1);
    let cand_input = &inputs[inputs.len() - 1].1;
    let cand_summary = summary_from_input(cand_input);
    let (lost_defects, gained_defects) = if reasons.is_empty() {
        diff_defects(&inputs[0].1, cand_input)
    } else {
        (Vec::new(), Vec::new())
    };
    let stage_deltas = if reasons.is_empty() {
        vec![compute_delta(&base_summary, &cand_summary)]
    } else {
        Vec::new()
    };
    let verdict = resolve_verdict(
        &VerdictContext {
            stage,
            baseline: &inputs[0],
            base_summary: &base_summary,
            cand_input,
            cand_summary: &cand_summary,
            thresholds,
        },
        reasons,
        repeat,
    );
    let (metadata, reports, differing) = collect_sides(inputs, &all_cases);

    Ok(EvalComparisonDocument {
        schema_version: SchemaVersion,
        suite,
        stage,
        config_sha256,
        budget_sha256,
        cases: all_cases.len(),
        metadata,
        reports,
        stage_deltas,
        lost_defects,
        gained_defects,
        differing,
        verdict,
    })
}

pub(super) fn read_compat_clone(input: &Input) -> Input {
    Input {
        suite: input.suite.clone(),
        stage: input.stage,
        models: input.models.clone(),
        variant: input.variant.clone(),
        judge: input.judge.clone(),
        revision: input.revision.clone(),
        suite_sha256: input.suite_sha256.clone(),
        runs_per_case: input.runs_per_case,
        config_sha256: input.config_sha256.clone(),
        budget_sha256: input.budget_sha256.clone(),
        skipped: input.skipped.clone(),
        summary: input.summary.clone(),
        voting_thresholds: Vec::new(),
        totals: input.totals.clone(),
        runs: input
            .runs
            .iter()
            .map(|r| InputRun {
                id: r.id.clone(),
                error: r.error.clone(),
                measured: r.measured.as_ref().map(|m| InputMeasured {
                    matched_expected: m.matched_expected,
                    correctness_findings: m.correctness_findings,
                    labelled_findings: m.labelled_findings,
                    unknown_kept: m.unknown_kept,
                    matched_defect_ids: m.matched_defect_ids.clone(),
                    missed_defects: m.missed_defects.clone(),
                    provider_errors: m.provider_errors,
                }),
            })
            .collect(),
    }
}

pub fn run_with_options(opts: &CompareOptions<'_>) -> anyhow::Result<ExitCode> {
    let inputs = opts
        .reports
        .iter()
        .map(|p| Ok((p.display().to_string(), read_report(p)?)))
        .collect::<Result<Vec<_>, Failure>>()?;
    let repeat = opts
        .repeat
        .map(|p| read_report(p).map(|r| (p.display().to_string(), r)))
        .transpose()?;
    let thresholds = opts.thresholds.map(read_thresholds).transpose()?;
    let doc = build_comparison(inputs, repeat, thresholds.as_ref())?;
    if let Some(md_path) = opts.markdown_summary {
        let md = render_markdown(&doc);
        fs::write(md_path, md)
            .map_err(|e| Failure::invalid(format!("{}: {e}", md_path.display())))?;
    }

    match opts.format {
        CompareFormat::Json => emit_json(&doc, opts.output)?,
        CompareFormat::Markdown => {
            let md = render_markdown(&doc);
            if let Some(path) = opts.output {
                fs::write(path, md)
                    .map_err(|e| Failure::invalid(format!("{}: {e}", path.display())))?;
            } else {
                print!("{md}");
            }
        }
    }
    Ok(exit_for_verdict(&doc.verdict))
}

/// Calibrates per-stage thresholds from 2+ repeated reports on the same commit/suite/stage.
pub fn calibrate(
    reports: &[PathBuf],
    margin: f64,
    output: Option<&Path>,
) -> anyhow::Result<ExitCode> {
    let inputs = reports
        .iter()
        .map(|p| Ok((p.display().to_string(), read_report(p)?)))
        .collect::<Result<Vec<_>, Failure>>()?;
    let reasons = compatibility_errors(&inputs);
    if !reasons.is_empty() {
        return Err(Failure::invalid(reasons.join("; ")).into());
    }

    let first = &inputs[0].1;
    let summaries: Vec<StageSummary> = inputs.iter().map(|(_, i)| summary_from_input(i)).collect();
    let recalls: Vec<f64> = summaries.iter().filter_map(|s| s.recall).collect();
    let fps: Vec<f64> = summaries
        .iter()
        .filter_map(|s| s.clean_false_positive_rate)
        .collect();
    let max_cost = summaries
        .iter()
        .map(|s| s.cost_known_micro_usd)
        .max()
        .unwrap_or(0);
    let max_p95 = summaries.iter().filter_map(|s| s.latency_ms_p95).max();

    let min_recall = (!recalls.is_empty()).then(|| {
        let low = recalls.iter().copied().fold(f64::INFINITY, f64::min);
        (low - margin).clamp(0.0, 1.0)
    });
    let max_recall_drop = (!recalls.is_empty()).then(|| {
        let low = recalls.iter().copied().fold(f64::INFINITY, f64::min);
        let high = recalls.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        ((high - low) + margin).clamp(0.0, 1.0)
    });
    let max_fp = (!fps.is_empty()).then(|| {
        let high = fps.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        (high + margin).clamp(0.0, 1.0)
    });
    let max_fp_inc = (!fps.is_empty()).then(|| {
        let low = fps.iter().copied().fold(f64::INFINITY, f64::min);
        let high = fps.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        ((high - low) + margin).clamp(0.0, 1.0)
    });

    let mut stages = BTreeMap::new();
    stages.insert(
        first.stage,
        StageThreshold {
            min_recall,
            max_recall_drop,
            max_clean_false_positive_rate: max_fp,
            max_clean_fp_increase: max_fp_inc,
            max_cost_micro_usd: (max_cost > 0).then(|| max_cost.saturating_mul(12) / 10),
            max_latency_p95_ms: max_p95.map(|ms| ms.saturating_mul(15) / 10 + 250),
            min_repeat_confirmations: 2,
        },
    );
    let policy = EvalThresholds {
        schema_version: SchemaVersion,
        suite: Some(first.suite.clone()),
        calibrated_from_revision: first.revision.clone(),
        stages,
    };
    let yaml = serde_saphyr::to_string(&policy)
        .map_err(|e| Failure::invalid(format!("cannot serialize thresholds: {e}")))?;
    if let Some(path) = output {
        fs::write(path, yaml).map_err(|e| Failure::invalid(format!("{}: {e}", path.display())))?;
    } else {
        print!("{yaml}");
    }

    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests;
