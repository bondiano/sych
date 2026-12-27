//! Command-line arguments for `sych eval` subcommands.

use std::path::PathBuf;

use clap::{Subcommand, ValueEnum};
use sych_core::eval_quality::EvalStage;

use super::{ModelSelection, Switch};

#[derive(Subcommand)]
pub enum EvalCommands {
    /// Run a fixture suite and compare significant states; fake models make no external calls
    Run(EvalRunArguments),
    /// Check a labelled quality suite: labels are complete and every evidence location and
    /// expected syntax shape resolves; never calls a model
    Validate(EvalValidateArguments),
    /// Review a labelled quality suite (end-to-end or per stage) and score it against labels
    Measure(EvalMeasureArguments),
    /// Put saved `eval measure` reports side by side with per-stage deltas, defect attribution,
    /// threshold gating and optional Markdown summary; never calls a model
    Compare(EvalCompareArguments),
    /// Calibrate per-stage quality thresholds from repeated `eval measure` reports on one commit
    Calibrate(EvalCalibrateArguments),
    /// Rescore a saved `eval measure` report by the owner's judgments of which label each
    /// correctness finding states; shows location and meaning scores; never calls a model
    Judge(EvalJudgeArguments),
    /// Write the judgments `eval judge` reads by asking a model, once per measured run, which
    /// label each located correctness finding states; quota-counted follow-ups of each run
    AutoJudge(EvalAutoJudgeArguments),
}

#[derive(clap::Args)]
pub struct EvalRunArguments {
    #[arg(long)]
    pub suite: PathBuf,
    /// Only `fake`: the harness suite is deterministic and offline
    #[arg(long, value_parser = ModelSelection::parse)]
    pub models: ModelSelection,
    /// Report path; stdout when omitted
    #[arg(long)]
    pub output: Option<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EvalStageArg {
    All,
    Discovery,
    Verification,
    Deduplication,
    Expectations,
    RevisionContinuity,
}

impl From<EvalStageArg> for EvalStage {
    fn from(arg: EvalStageArg) -> Self {
        match arg {
            EvalStageArg::All => Self::All,
            EvalStageArg::Discovery => Self::Discovery,
            EvalStageArg::Verification => Self::Verification,
            EvalStageArg::Deduplication => Self::Deduplication,
            EvalStageArg::Expectations => Self::Expectations,
            EvalStageArg::RevisionContinuity => Self::RevisionContinuity,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CompareFormat {
    Json,
    Markdown,
}

#[derive(clap::Args)]
pub struct EvalMeasureArguments {
    /// Directory of `<id>.yaml` cases of one split
    #[arg(long)]
    pub suite: PathBuf,
    /// Repository for `repository_fixture` cases, as NAME=PATH; repeatable
    #[arg(long, value_name = "NAME=PATH")]
    pub repo: Vec<String>,
    /// Server config with the model profile, budgets and store (optional for `--stage deduplication`)
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Model profile of `--config` (defaults to `roles` when `--provider-script` or `--stage deduplication` is set)
    #[arg(long, value_parser = ModelSelection::parse, default_value = "roles")]
    pub models: ModelSelection,
    /// Only these case ids (repeatable); all cases when omitted
    #[arg(long = "case", value_name = "ID")]
    pub cases: Vec<String>,
    /// Reviews per case, to see the variation of a nondeterministic model
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=10))]
    pub runs: u32,
    /// An earlier report of this suite and config: each of its runs is verified again on the
    /// candidates that run discovered, with no new search, instead of `--runs` new reviews
    #[arg(long, value_name = "REPORT", conflicts_with = "runs")]
    pub replay: Option<PathBuf>,
    /// Pipeline stage to evaluate (`all`, `discovery`, `verification`, `deduplication`, `expectations`)
    #[arg(long, value_enum, default_value = "all")]
    pub stage: EvalStageArg,
    /// Versioned stage boundary input (`EvalStageInput` JSON) for verification or deduplication
    #[arg(long, value_name = "PATH", conflicts_with = "replay")]
    pub stage_input: Option<PathBuf>,
    /// Export discovered candidates as a versioned `Verification` `EvalStageInput` JSON file
    #[arg(long, value_name = "PATH")]
    pub export_stage_inputs: Option<PathBuf>,
    /// Deterministic file-backed `ModelProvider` script for offline zero-credential checks
    #[arg(long, value_name = "PATH")]
    pub provider_script: Option<PathBuf>,
    /// Git commit revision recorded on the report metadata
    #[arg(long, value_name = "SHA")]
    pub revision: Option<String>,
    /// Cumulative suite spend cap in micro-USD; stops before running additional cases
    #[arg(long, value_name = "MICRO_USD")]
    pub spend_cap_micro_usd: Option<u64>,
    /// `c` is the default pipeline; `b` skips the high-risk search; `a` is one reviewer over
    /// the diff: no semantic facts, no high-risk search, no verifier
    #[arg(long, value_enum, default_value = "c")]
    pub variant: PipelineVariant,
    #[arg(long, value_enum, default_value = "on")]
    pub semantic: Switch,
    #[arg(long)]
    pub output: Option<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PipelineVariant {
    A,
    B,
    C,
}

#[derive(clap::Args)]
pub struct EvalCompareArguments {
    /// `eval measure` reports, in the order they are shown (baseline first, candidate last)
    #[arg(required = true, num_args = 2..)]
    pub reports: Vec<PathBuf>,
    /// Repeat report of the candidate on the same commit SHA to confirm a below-threshold drop
    #[arg(long, value_name = "REPORT")]
    pub repeat: Option<PathBuf>,
    /// Versioned per-stage thresholds YAML (`EvalThresholds`)
    #[arg(long, value_name = "YAML")]
    pub thresholds: Option<PathBuf>,
    /// Primary output format (`json` or `markdown`)
    #[arg(long, value_enum, default_value = "json")]
    pub format: CompareFormat,
    /// Optional path to write a Markdown job summary alongside the primary output
    #[arg(long, value_name = "PATH")]
    pub markdown_summary: Option<PathBuf>,
    #[arg(long)]
    pub output: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct EvalCalibrateArguments {
    /// Repeated `eval measure` reports from the same commit, suite and stage
    #[arg(required = true, num_args = 2..)]
    pub reports: Vec<PathBuf>,
    /// Extra safety margin added around observed recall/FP spread (0.0..=1.0)
    #[arg(long, default_value_t = 0.02)]
    pub margin: f64,
    /// Output YAML path; stdout when omitted
    #[arg(long)]
    pub output: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct EvalJudgeArguments {
    /// `eval measure` report
    pub report: PathBuf,
    /// YAML list of `{case, run, finding, label}` and `{case, run, unknown_kept}` judgments
    #[arg(long)]
    pub judgments: PathBuf,
    #[arg(long)]
    pub output: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct EvalAutoJudgeArguments {
    /// `eval measure` report
    pub report: PathBuf,
    /// The server config the report was measured with: its store holds the runs
    #[arg(long)]
    pub config: PathBuf,
    /// `roles` or one model profile of `--config`
    #[arg(long, value_parser = ModelSelection::parse)]
    pub models: ModelSelection,
    /// Judgments file for `eval judge --judgments`; stdout when omitted
    #[arg(long)]
    pub output: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct EvalValidateArguments {
    /// Directory of `<id>.yaml` cases of one split
    #[arg(long)]
    pub suite: PathBuf,
    /// Repository for `repository_fixture` cases, as NAME=PATH; repeatable
    #[arg(long, value_name = "NAME=PATH")]
    pub repo: Vec<String>,
    #[arg(long)]
    pub output: Option<PathBuf>,
}
