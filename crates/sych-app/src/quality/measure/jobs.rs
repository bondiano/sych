//! Stage-input loading, job planning, config/suite digesting, and deterministic deduplication
//! execution helpers for `sych eval measure`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::{fs, str};

use sych_core::analysis::Discovered;
use sych_core::config::{ServerConfig, parse_yaml};
use sych_core::eval_quality::{
    EvalStageInput, EvalStageInputPayload, SymbolicCandidate, SymbolicLocation,
    VerificationStageCase,
};
use sych_core::{canonical_sha256, decode, sha256};

use super::super::QualityCase;
use super::super::dedup;
use super::super::expectations;
use super::super::replay::frozen;
use super::super::revision_continuity;
use super::super::score::Totals;
use super::super::scripted_provider::ScriptedProvider;
use super::super::stages::Spread;
use super::{MeasureArguments, Report, new_report};
use crate::errors::Failure;
use crate::output::emit_json;

pub(super) enum CaseInput {
    Fresh,
    Replay(Vec<Discovered>),
    VerificationStage(VerificationStageCase),
}

pub(super) type MeasureJob<'a> = (&'a QualityCase, u32, CaseInput);

pub(super) fn config_digests(
    path: Option<&Path>,
) -> Result<(Option<String>, Option<String>), Failure> {
    let Some(path) = path else {
        return Ok((None, None));
    };
    let config_bytes =
        fs::read(path).map_err(|e| Failure::invalid(format!("{}: {e}", path.display())))?;
    let config_sha256 = sha256(&config_bytes).to_string();
    let budget_sha256 = str::from_utf8(&config_bytes)
        .ok()
        .and_then(|text| parse_yaml::<ServerConfig>(&path.display().to_string(), text).ok())
        .and_then(|server| canonical_sha256(&server.budgets).ok())
        .map(|digest| digest.to_string());
    Ok((Some(config_sha256), budget_sha256))
}

pub(super) fn read_stage_input(path: &Path) -> Result<(EvalStageInput, String), Failure> {
    let raw = fs::read_to_string(path)
        .map_err(|e| Failure::invalid(format!("{}: {e}", path.display())))?;
    let digest = sha256(raw.as_bytes()).to_string();
    let input: EvalStageInput = decode(&raw)
        .map_err(|e| Failure::invalid(format!("{}: invalid stage input: {e}", path.display())))?;
    Ok((input, digest))
}

pub(super) fn suite_digest(paths: &[(PathBuf, String)]) -> String {
    let mut combined = String::new();
    for (path, id) in paths {
        let bytes = fs::read(path).unwrap_or_default();
        combined.push_str(id);
        combined.push('\0');
        combined.push_str(&sha256(&bytes).to_string());
        combined.push('\n');
    }
    sha256(combined.as_bytes()).to_string()
}

pub(super) fn export_verification_case(
    case: &QualityCase,
    discovered: &[Discovered],
) -> VerificationStageCase {
    let mut candidates = Vec::new();
    for found in discovered {
        for cand in &found.candidates {
            let idx = candidates.len() + 1;
            let anchors = cand
                .anchors
                .iter()
                .map(|a| SymbolicLocation {
                    side: a.side,
                    path: a.path.clone(),
                    start_line: a.start_line,
                    end_line: a.end_line,
                })
                .collect();
            candidates.push(SymbolicCandidate {
                id: format!("cand-{idx}"),
                defect_id: None,
                category: cand.category,
                claim: cand.claim.clone(),
                conditions: cand.conditions.clone(),
                causal_chain: cand.causal_chain.clone(),
                consequence: cand.consequences.join("; "),
                anchors,
                proposed_severity: cand.proposed_severity,
                disproof_question: cand.refutation.clone(),
                rule_id: None,
                provenance_slot: cand.provenance.as_ref().map(|p| p.slot),
                provenance_profile: cand.provenance.as_ref().map(|p| p.profile.clone()),
                provenance_model: cand.provenance.as_ref().and_then(|p| p.model.clone()),
            });
        }
    }
    VerificationStageCase {
        case_id: case.id.clone(),
        pair: case.pair.clone(),
        candidates,
    }
}

pub(super) fn run_deduplication_stage(args: &MeasureArguments<'_>) -> anyhow::Result<ExitCode> {
    let stage_path = args
        .stage_input
        .ok_or_else(|| Failure::invalid("--stage deduplication requires --stage-input <PATH>"))?;
    let (stage_input, input_digest) = read_stage_input(stage_path)?;
    let EvalStageInputPayload::Deduplication { cases } = stage_input.payload else {
        return Err(Failure::invalid(format!(
            "{}: expected deduplication stage input",
            stage_path.display()
        ))
        .into());
    };

    let (config_sha256, budget_sha256) = config_digests(args.config)?;
    let mut report = new_report(
        args,
        Some(input_digest),
        config_sha256,
        budget_sha256,
        "deterministic/dedup".into(),
    );
    report.runs_per_case = 1;
    let selected: Vec<_> = cases
        .into_iter()
        .filter(|c| args.cases.is_empty() || args.cases.contains(&c.case_id))
        .collect();
    if selected.is_empty() {
        return Err(Failure::invalid("no deduplication stage cases selected").into());
    }

    let mut per_run = vec![Totals::default()];
    for case in &selected {
        let run = dedup::run_case(case, 1);
        report.totals.add(&run);
        per_run[0].add(&run);
        report
            .by_language
            .entry(case.language.clone())
            .or_default()
            .add(&run);
        report.runs.push(run);
    }
    report.totals.finish();
    per_run[0].finish();
    report.spread = Spread::of(&per_run);
    report.by_language.values_mut().for_each(Totals::finish);
    let missing = u32::try_from(report.skipped.len()).unwrap_or(u32::MAX);
    report.summary = report.totals.to_stage_summary(args.stage, missing);
    emit_json(&report, args.output)?;
    Ok(ExitCode::SUCCESS)
}

pub(super) fn run_expectations_stage(args: &MeasureArguments<'_>) -> anyhow::Result<ExitCode> {
    let stage_path = args
        .stage_input
        .ok_or_else(|| Failure::invalid("--stage expectations requires --stage-input <PATH>"))?;
    let script_path = args.provider_script.ok_or_else(|| {
        Failure::invalid("--stage expectations requires --provider-script <PATH>")
    })?;
    let scripted = Arc::new(ScriptedProvider::from_file(script_path)?);
    let (stage_input, input_digest) = read_stage_input(stage_path)?;
    let EvalStageInputPayload::Expectations { cases } = stage_input.payload else {
        return Err(Failure::invalid(format!(
            "{}: expected expectations stage input",
            stage_path.display()
        ))
        .into());
    };

    let (config_sha256, budget_sha256) = config_digests(args.config)?;
    let mut report = new_report(
        args,
        Some(input_digest),
        config_sha256,
        budget_sha256,
        scripted.model_name().to_owned(),
    );
    report.runs_per_case = 1;
    let selected: Vec<_> = cases
        .into_iter()
        .filter(|c| args.cases.is_empty() || args.cases.contains(&c.case_id))
        .collect();
    if selected.is_empty() {
        return Err(Failure::invalid("no expectations stage cases selected").into());
    }

    let mut per_run = vec![Totals::default()];
    for case in &selected {
        let run = expectations::run_case(case, &scripted, 1);
        report.totals.add(&run);
        per_run[0].add(&run);
        report
            .by_language
            .entry(case.language.clone())
            .or_default()
            .add(&run);
        report.runs.push(run);
    }
    report.totals.finish();
    per_run[0].finish();
    report.spread = Spread::of(&per_run);
    report.by_language.values_mut().for_each(Totals::finish);
    let missing = u32::try_from(report.skipped.len()).unwrap_or(u32::MAX);
    report.summary = report.totals.to_stage_summary(args.stage, missing);
    emit_json(&report, args.output)?;
    Ok(ExitCode::SUCCESS)
}

pub(super) fn run_revision_continuity_stage(
    args: &MeasureArguments<'_>,
) -> anyhow::Result<ExitCode> {
    if args.replay.is_some() {
        return Err(Failure::invalid(
            "--replay is not used by --stage revision-continuity; its cases come from --stage-input",
        )
        .into());
    }

    if args.runs != 1 {
        return Err(Failure::invalid(
            "--runs must be 1 for --stage revision-continuity; scripted cases run once deterministically",
        )
        .into());
    }

    let stage_path = args.stage_input.ok_or_else(|| {
        Failure::invalid("--stage revision-continuity requires --stage-input <PATH>")
    })?;
    let script_path = args.provider_script.ok_or_else(|| {
        Failure::invalid("--stage revision-continuity requires --provider-script <PATH>")
    })?;
    let scripted = Arc::new(ScriptedProvider::from_file(script_path)?);
    let (stage_input, input_digest) = read_stage_input(stage_path)?;
    let EvalStageInputPayload::RevisionContinuity { cases } = stage_input.payload else {
        return Err(Failure::invalid(format!(
            "{}: expected revision_continuity stage input",
            stage_path.display()
        ))
        .into());
    };

    let (config_sha256, budget_sha256) = config_digests(args.config)?;
    let mut report = new_report(
        args,
        Some(input_digest),
        config_sha256,
        budget_sha256,
        scripted.model_name().to_owned(),
    );
    report.runs_per_case = 1;
    let selected: Vec<_> = cases
        .into_iter()
        .filter(|c| args.cases.is_empty() || args.cases.contains(&c.case_id))
        .collect();
    if selected.is_empty() {
        return Err(Failure::invalid("no revision-continuity stage cases selected").into());
    }

    let mut per_run = vec![Totals::default()];
    for case in &selected {
        let run = revision_continuity::run_case(case, &scripted, 1);
        report.totals.add(&run);
        per_run[0].add(&run);
        report
            .by_language
            .entry(case.language.clone())
            .or_default()
            .add(&run);
        report.runs.push(run);
    }
    report.totals.finish();
    per_run[0].finish();
    report.spread = Spread::of(&per_run);
    report.by_language.values_mut().for_each(Totals::finish);
    let missing = u32::try_from(report.skipped.len()).unwrap_or(u32::MAX);
    report.summary = report.totals.to_stage_summary(args.stage, missing);
    emit_json(&report, args.output)?;
    Ok(ExitCode::SUCCESS)
}

pub(super) fn build_jobs<'a>(
    args: &MeasureArguments<'_>,
    config_path: &Path,
    cases: &'a [QualityCase],
    report: &mut Report,
) -> anyhow::Result<(Vec<MeasureJob<'a>>, Vec<String>)> {
    if let Some(stage_path) = args.stage_input {
        let (stage_input, input_digest) = read_stage_input(stage_path)?;
        let EvalStageInputPayload::Verification { cases: stage_cases } = stage_input.payload else {
            return Err(Failure::invalid(format!(
                "{}: expected verification stage input",
                stage_path.display()
            ))
            .into());
        };
        report.suite_sha256 = Some(input_digest);
        let mut out = Vec::new();
        let mut missed = Vec::new();
        for stage_case in stage_cases {
            if !args.cases.is_empty() && !args.cases.contains(&stage_case.case_id) {
                continue;
            }

            match cases.iter().find(|c| c.id == stage_case.case_id) {
                Some(case) => {
                    for run in 1..=args.runs {
                        out.push((case, run, CaseInput::VerificationStage(stage_case.clone())));
                    }
                }
                None => missed.push(format!(
                    "{}: not present in suite {}",
                    stage_case.case_id,
                    args.suite.display()
                )),
            }
        }
        return Ok((out, missed));
    }

    if let Some(prior_report) = args.replay {
        let (stored, mut unselected) = frozen(
            prior_report,
            config_path,
            report.config_sha256.as_deref().unwrap_or_default(),
            report.budget_sha256.as_deref(),
        )?;
        let mut out = Vec::new();
        for f in stored {
            match cases.iter().find(|c| c.id == f.id) {
                Some(case) => out.push((case, f.run, CaseInput::Replay(f.discovered))),
                None => unselected.push(format!(
                    "{} run {}: not a selected case of this suite",
                    f.id, f.run
                )),
            }
        }
        return Ok((out, unselected));
    }

    let fresh = cases
        .iter()
        .flat_map(|c| (1..=args.runs).map(move |run| (c, run, CaseInput::Fresh)))
        .collect();
    Ok((fresh, Vec::new()))
}
