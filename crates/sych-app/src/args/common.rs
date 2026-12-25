//! Shared CLI argument types and value enums used across `sych` subcommands.

use std::path::PathBuf;

use clap::ValueEnum;
use sych_core::ReviewDepthMode;

use super::{Output, ReportOutput};

#[derive(clap::Args)]
pub struct ShowArguments {
    #[arg(long)]
    pub run: String,
    /// Repository containing the run's pinned source
    #[arg(long, default_value = ".")]
    pub repo: PathBuf,
    #[arg(long)]
    pub config: Option<PathBuf>,
    #[command(flatten)]
    pub out: ReportOutput,
}

#[derive(clap::Args)]
pub struct ExplainArguments {
    #[arg(long)]
    pub run: String,
    /// Obligation id or rule id
    #[arg(long)]
    pub obligation: String,
    #[arg(long)]
    pub config: Option<PathBuf>,
    #[command(flatten)]
    pub out: Output,
}

#[derive(clap::Args)]
pub struct ConfigInitArguments {
    /// Personal mode (the only mode available so far)
    #[arg(long, required = true)]
    pub personal: bool,
    #[arg(long, default_value = "sych.yaml")]
    pub output: PathBuf,
}

#[derive(clap::Args)]
pub struct ConfigValidateArguments {
    /// Server config; engine defaults when omitted
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Repository whose working-tree `.sych/` is validated
    #[arg(long)]
    pub repo: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelSelection {
    Fake,
    /// Each role starts at its `models.roles` profile and follows its fallback chain.
    Roles,
    Profile(String),
}

impl ModelSelection {
    pub(super) fn parse(value: &str) -> Result<Self, String> {
        match value {
            "" => Err("expected `fake`, `roles` or a model profile name".into()),
            "fake" => Ok(Self::Fake),
            "roles" => Ok(Self::Roles),
            name => Ok(Self::Profile(name.to_owned())),
        }
    }

    /// Resolve an omitted CLI selector from the validated trusted config.
    pub fn for_review(explicit: Option<&Self>, configured: Option<&str>) -> Self {
        match (explicit, configured) {
            (Some(models), _) => models.clone(),
            (None, Some("roles")) => Self::Roles,
            (None, Some(name)) if name != "fake" => Self::Profile(name.to_owned()),
            (None, configured) => {
                if configured.is_none() {
                    eprintln!(
                        "No model was selected or called. Set default_models in your user config or pass --config and --models to enable models."
                    );
                }

                Self::Fake
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Switch {
    On,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum CliReviewDepth {
    FastStatic,
    Standard,
    DeepVerification,
}

impl From<CliReviewDepth> for ReviewDepthMode {
    fn from(value: CliReviewDepth) -> Self {
        match value {
            CliReviewDepth::FastStatic => Self::FastStatic,
            CliReviewDepth::Standard => Self::Standard,
            CliReviewDepth::DeepVerification => Self::DeepVerification,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum ExitPolicy {
    /// Advisory findings never fail the CLI
    Operational,
    Strict,
}
