//! Server, operator and maintenance subcommand arguments (`serve`, `publish`, `cancel`,
//! `rerun`, `reconcile`, `db`, `cache`).

use std::path::PathBuf;

use super::{ModelSelection, Switch};

#[derive(clap::Args)]
pub struct ServeArguments {
    /// Server config; its `scm` connections, storage and http bind are used
    #[arg(long)]
    pub config: PathBuf,
    /// Model profile name, `roles` for the configured role plan, or `fake`
    #[arg(long, value_parser = ModelSelection::parse, default_value = "roles")]
    pub models: ModelSelection,
    /// Semantic facts from pinned language servers
    #[arg(long, value_enum, default_value = "on")]
    pub semantic: Switch,
}

#[derive(clap::Args)]
pub struct RunActionArguments {
    #[arg(long)]
    pub config: PathBuf,
    #[arg(long)]
    pub run: String,
    /// Configured API client this action is taken as
    #[arg(long = "as", value_name = "CLIENT")]
    pub actor: String,
}

#[derive(clap::Args)]
pub struct RerunArguments {
    #[arg(long)]
    pub config: PathBuf,
    /// Numeric change id
    #[arg(long)]
    pub change: i64,
    #[arg(long, value_parser = ["economical", "deep"], default_value = "economical")]
    pub profile: String,
    /// Configured API client this action is taken as
    #[arg(long = "as", value_name = "CLIENT")]
    pub actor: String,
}

#[derive(clap::Args)]
pub struct ReconcileArguments {
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Only this change (its numeric id)
    #[arg(long)]
    pub change: Option<i64>,
    /// Publication operation an operator allows to be created again
    #[arg(long, requires_all = ["actor", "reason"])]
    pub allow_create: Option<i64>,
    /// Who decides: a configured API client with the writer role, recorded in the audit log
    #[arg(long)]
    pub actor: Option<String>,
    /// Why a duplicate is acceptable; recorded in the audit log
    #[arg(long)]
    pub reason: Option<String>,
}

/// Commands that only need the storage location.
#[derive(clap::Args)]
pub struct StoreArguments {
    #[arg(long)]
    pub config: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct DbImportArguments {
    /// Consistent `SQLite` snapshot; stop all writers and GC before taking it
    #[arg(long)]
    pub source: PathBuf,
    /// `PostgreSQL` target and the matching artifact directory
    #[arg(long)]
    pub config: PathBuf,
}

#[derive(clap::Args)]
pub struct CachePruneArguments {
    /// List what would be deleted without deleting
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long)]
    pub config: Option<PathBuf>,
}
