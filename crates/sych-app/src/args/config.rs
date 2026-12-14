//! Arguments of `sych config learn` and `sych config bootstrap`.

use std::path::PathBuf;

use super::ModelSelection;

#[derive(clap::Args)]
pub struct ConfigLearnArguments {
    /// Server config with the store and the model profiles; the user config when omitted
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Repository whose working-tree `.sych/` the proposals are checked against and written to
    #[arg(long, default_value = ".")]
    pub repo: PathBuf,
    /// The reviewed repository in the store (`OWNER/NAME`); needed when the store holds several
    #[arg(long, value_name = "OWNER/NAME")]
    pub repository: Option<String>,
    /// Findings settled in the last N days, as `90d`
    #[arg(long, default_value = "90d", value_parser = days)]
    pub since: u32,
    /// Findings a cluster needs, on at least two changes, before the model is asked
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(2..))]
    pub min_occurrences: u32,
    /// `roles` or one model profile (`budgets.config_learn`); `fake` prints the clusters only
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
