use std::process::ExitCode;

use crate::args::{EvalMeasureArguments, PipelineVariant, Switch};
use crate::quality::{self, MeasureArguments};

pub fn run(args: &EvalMeasureArguments) -> anyhow::Result<ExitCode> {
    let a = args;
    quality::measure(&MeasureArguments {
        suite: &a.suite,
        repos: &a.repo,
        config: a.config.as_deref(),
        models: &a.models,
        cases: &a.cases,
        runs: a.runs,
        variant: match a.variant {
            PipelineVariant::A => "A",
            PipelineVariant::B => "B",
            PipelineVariant::C => "C",
        },
        risk_audit: a.variant == PipelineVariant::C,
        verify: a.variant != PipelineVariant::A,
        // Baseline A sees the diff with minimal context only.
        semantic: if a.variant == PipelineVariant::A {
            Switch::Off
        } else {
            a.semantic
        },
        replay: a.replay.as_deref(),
        stage: a.stage.into(),
        stage_input: a.stage_input.as_deref(),
        export_stage_inputs: a.export_stage_inputs.as_deref(),
        provider_script: a.provider_script.as_deref(),
        revision: a.revision.as_deref(),
        spend_cap_micro_usd: a.spend_cap_micro_usd,
        output: a.output.as_deref(),
    })
}
