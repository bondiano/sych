//! Arguments of `sych config learn` and `sych config bootstrap`.

use std::path::PathBuf;

use super::ModelSelection;

/// Where `sych config learn` reads historical review signals from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum LearnSource {
    /// Settled findings without a rule in the local or server store (default)
    #[default]
    Findings,
    /// Closed pull-request review threads fetched read-only from GitHub
    #[value(name = "human-reviews")]
    HumanReviews,
}

#[derive(clap::Args)]
pub struct ConfigLearnArguments {
    /// Server config with the store and the model profiles; the user config when omitted
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Repository whose working-tree `.sych/` the proposals are checked against and written to
    #[arg(long, default_value = ".")]
    pub repo: PathBuf,
    /// Where to learn from: `findings` (default) or `human-reviews` (GitHub closed PR threads)
    #[arg(long, value_enum, default_value_t = LearnSource::Findings)]
    pub source: LearnSource,
    /// Target repository (`OWNER/NAME`, or a GitHub URL for `--source human-reviews`)
    #[arg(long, value_name = "OWNER/NAME")]
    pub repository: Option<String>,
    /// History window in days, as `90d`
    #[arg(long, default_value = "90d", value_parser = days)]
    pub since: u32,
    /// Minimum occurrences (findings, or independent PRs for `human-reviews`) before calling a model
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(2..))]
    pub min_occurrences: u32,
    /// `roles` or one model profile (`budgets.config_learn`); `fake` prints eligible clusters only
    #[arg(long, value_parser = ModelSelection::parse, default_value = "roles")]
    pub models: ModelSelection,
    /// Append the accepted entries to `.sych/rules.yaml` and `.sych/effects.yaml`
    #[arg(long)]
    pub write: bool,
}

#[derive(clap::Args)]
pub struct ConfigBootstrapArguments {
    /// Config with the model profiles; the user config when omitted
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Repository whose `HEAD` commit is read; files are written to its working tree
    #[arg(long, default_value = ".")]
    pub repo: PathBuf,
    /// `fake` (the static pass only), `roles` or one model profile (`budgets.config_bootstrap`);
    /// defaults to `default_models` in the config, else `fake`
    #[arg(long, value_parser = ModelSelection::parse)]
    pub models: Option<ModelSelection>,
    #[command(flatten)]
    pub cost: CallCost,
    /// Write the files to `.sych/` as well as printing them
    #[arg(long)]
    pub write: bool,
    /// With `--write`, replace `.sych/` files that exist
    #[arg(long, requires = "write")]
    pub force: bool,
}

/// What one model call of a command may spend, asked before it.
#[derive(clap::Args)]
pub struct CallCost {
    /// Print the upper bound of the model call (tokens, money) and stop before it
    #[arg(long)]
    pub estimate: bool,
    /// Call without asking when the upper bound is over `confirm_above_micro_usd`
    #[arg(long, conflicts_with = "estimate")]
    pub yes: bool,
}

fn days(text: &str) -> Result<u32, String> {
    text.strip_suffix('d')
        .and_then(|n| n.parse::<u32>().ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("expected days such as `90d`, got `{text}`"))
}
