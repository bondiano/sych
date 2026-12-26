use std::io::{self, IsTerminal};
use std::process::ExitCode;

use clap::Parser;
use sych_app::args::{
    AuthCommands, CacheCommands, Cli, Commands, ConfigCommands, DbCommands, EvalCommands,
    KeptChecksCommands, SchemaCommands,
};
use sych_app::commands::{
    ask, auth_chatgpt, cache_prune, config_bootstrap, config_init, config_learn, config_validate,
    db_import, db_migrate, doctor, eval_measure, eval_run, eval_validate, explain, handoff,
    kept_checks, reconcile, review, run_action, schema, semantic, serve, setup, show, tour,
};
use sych_app::quality::{auto_judge, compare, judge};
use sych_app::run_command;
use sych_app::server::Role;
use tracing_subscriber::EnvFilter;

/// Sych crates log at `info`, dependencies only from `warn`; `SYCH_LOG` overrides it with
/// the usual filter syntax, e.g. `SYCH_LOG=debug` or `SYCH_LOG=sych_adapters=trace`.
const DEFAULT_LOG: &str = "warn,sych_app=info,sych_adapters=info,sych_storage=info";

fn main() -> ExitCode {
    let filter =
        EnvFilter::try_from_env("SYCH_LOG").unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .with_ansi(io::stderr().is_terminal())
        .with_target(false)
        .without_time()
        .init();

    match Cli::parse().command {
        Commands::Review(args) => run_command("review", || review::run(&args)),
        Commands::Semantic(args) => run_command("semantic", || semantic::run(&args)),
        Commands::Show(args) => run_command("show", || show::run(&args)),
        Commands::Explain(args) => run_command("explain", || explain::run(&args)),
        Commands::Tour(args) => run_command("tour", || tour::run(&args)),
        Commands::Ask(args) => run_command("ask", || ask::run(&args)),
        Commands::Handoff(args) => run_command("handoff", || handoff::run(&args)),
        Commands::Doctor(args) => run_command("doctor", || doctor::run(&args)),
        Commands::Setup(args) => run_command("setup", || setup::run(&args)),
        Commands::Config(ConfigCommands::Init(args)) => {
            run_command("config init", || config_init::run(&args))
        }
        Commands::Config(ConfigCommands::Validate(args)) => {
            run_command("config validate", || config_validate::run(&args))
        }
        Commands::Config(ConfigCommands::Learn(args)) => {
            run_command("config learn", || config_learn::run(&args))
        }
        Commands::Config(ConfigCommands::Bootstrap(args)) => {
            run_command("config bootstrap", || config_bootstrap::run(&args))
        }
        Commands::Eval(EvalCommands::Run(args)) => run_command("eval run", || eval_run::run(&args)),
        Commands::Eval(EvalCommands::Validate(args)) => {
            run_command("eval validate", || eval_validate::run(&args))
        }
        Commands::Eval(EvalCommands::Measure(args)) => {
            run_command("eval measure", || eval_measure::run(&args))
        }
        Commands::Eval(EvalCommands::Compare(args)) => run_command("eval compare", || {
            compare::run_with_options(&compare::CompareOptions {
                reports: &args.reports,
                repeat: args.repeat.as_deref(),
                thresholds: args.thresholds.as_deref(),
                format: args.format,
                markdown_summary: args.markdown_summary.as_deref(),
                output: args.output.as_deref(),
            })
        }),
        Commands::Eval(EvalCommands::Calibrate(args)) => run_command("eval calibrate", || {
            compare::calibrate(&args.reports, args.margin, args.output.as_deref())
        }),
        Commands::Eval(EvalCommands::Judge(args)) => run_command("eval judge", || {
            judge::run(&args.report, &args.judgments, args.output.as_deref())
        }),
        Commands::Eval(EvalCommands::AutoJudge(args)) => {
            run_command("eval auto-judge", || auto_judge::run(&args))
        }
        Commands::Db(DbCommands::Migrate(args)) => {
            run_command("db migrate", || db_migrate::run(&args))
        }
        Commands::Db(DbCommands::ImportSqlite(args)) => {
            run_command("db import-sqlite", || db_import::run(&args))
        }
        Commands::Schema(cmd) => dispatch_schema(cmd),
        Commands::Auth(AuthCommands::Chatgpt(args)) => {
            run_command("auth chatgpt", || auth_chatgpt::run(&args))
        }
        Commands::Cache(CacheCommands::Prune(args)) => {
            run_command("cache prune", || cache_prune::run(&args))
        }
        Commands::Serve(args) => run_command("serve", || serve::run(&args, Role::All)),
        Commands::Api(args) => run_command("api", || serve::run(&args, Role::Api)),
        Commands::Worker(args) => run_command("worker", || serve::run(&args, Role::Worker)),
        Commands::Reconcile(args) => run_command("reconcile", || reconcile::run(&args)),
        Commands::Publish(args) => run_command("publish", || run_action::publish(&args)),
        Commands::Cancel(args) => run_command("cancel", || run_action::cancel(&args)),
        Commands::Rerun(args) => run_command("rerun", || run_action::rerun(&args)),
        Commands::KeptChecks(cmd) => dispatch_kept_checks(cmd),
    }
}

fn dispatch_schema(cmd: SchemaCommands) -> ExitCode {
    match cmd {
        SchemaCommands::Check(args) => run_command("schema check", || schema::check(&args)),
        SchemaCommands::Baseline(args) => {
            run_command("schema baseline", || schema::baseline(&args))
        }
        SchemaCommands::Snapshot(args) => {
            run_command("schema snapshot", || schema::snapshot(&args))
        }
        SchemaCommands::Extract(args) => run_command("schema extract", || schema::extract(&args)),
        SchemaCommands::Rules(args) => run_command("schema rules", || schema::rules(&args)),
        SchemaCommands::Explain(args) => run_command("schema explain", || schema::explain(&args)),
        SchemaCommands::ManifestSchema(args) => {
            run_command("schema manifest-schema", || schema::manifest_schema(&args))
        }
    }
}

fn dispatch_kept_checks(cmd: KeptChecksCommands) -> ExitCode {
    match cmd {
        KeptChecksCommands::List(args) => {
            run_command("kept-checks list", || kept_checks::list(&args))
        }
        KeptChecksCommands::Keep(args) => {
            run_command("kept-checks keep", || kept_checks::keep(&args))
        }
        KeptChecksCommands::Retire(args) => {
            run_command("kept-checks retire", || kept_checks::retire(&args))
        }
    }
}
