use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use sych_adapters::git::capture_local_head;
use sych_core::config::{Mode, RunMode, ServerConfig};
use sych_core::scm::ScmErrorKind;
use sych_core::{MicroUsd, RoutingBudget, SnapshotHeadKind, redact};
use sych_storage::Storage;
use tokio::time;

use crate::args::{ModelSelection, ReportOutput, ReviewArguments};
use crate::backend::{self, ResolveError};
use crate::commands::prompt;
use crate::errors::Failure;
use crate::output::{
    EmitMode, emit, emit_json, emit_report_with_source_repo, validate_report_output,
};
use crate::render::ReportFormat;
use crate::server::App;
use crate::server::build::{EngineConfig, connections, engine};
use crate::server::requests::RequestError;
use crate::storage::{block_on, store_config};
use crate::{config, render, render_sarif, review};

mod target;

pub fn run(args: &ReviewArguments) -> anyhow::Result<ExitCode> {
    run_with_tty(args, io::stdout().is_terminal())
}

pub fn run_with_tty(args: &ReviewArguments, stdout_is_tty: bool) -> anyhow::Result<ExitCode> {
    let terminal = terminal_summary(&args.out, stdout_is_tty);
    validate_report_output(&args.out, EmitMode::Review { terminal })?;
    if let Some(change) = &args.change {
        return change_review(args, change, stdout_is_tty);
    }

    let resolved = target::resolve(args)?;
    let source_repo = resolved.comparison.repo.clone();
    let is_remote = resolved.remote.is_some();
    let mut request = request(args, resolved);
    request.head_kind = match (args.staged, args.worktree) {
        (true, _) => SnapshotHeadKind::Staged,
        (_, true) => SnapshotHeadKind::Worktree,
        _ => SnapshotHeadKind::Committed,
    };
    let local_head = if let Some(label) = render::uncommitted_label(request.head_kind) {
        if request.comparison.head != "HEAD" {
            return Err(Failure::invalid(
                "--staged and --worktree require HEAD as the reviewed head",
            )
            .into());
        }

        let head = capture_local_head(&request.comparison.repo, request.head_kind)?;
        if !terminal {
            eprintln!("Reviewing {label}.");
        }

        Some(head)
    } else {
        if !is_remote {
            target::warn_dirty(&request.comparison.repo);
        }

        None
    };
    if args.project.project {
        request.models = Some(project_models(args.models.as_ref())?);
        let mut paths = args.project.paths.clone();
        paths.sort();
        paths.dedup();
        request.project = Some(paths);
        request.compare = args.project.compare;
    }

    request.gate = gate(args)?;
    let report = match review::run_local_cli(request, local_head)? {
        review::Reviewed::Report(report) => report,
        review::Reviewed::Estimate(estimate) => {
            let text = match args.out.format {
                Some(ReportFormat::Json) => render::json(&estimate)? + "\n",
                _ => review::estimate_text(&estimate),
            };
            io::stdout().write_all(text.as_bytes())?;
            return Ok(ExitCode::SUCCESS);
        }
    };
    let r = &report.review_result;
    // The result is saved before it is written; `sych show` can still print it.
    emit_report_with_source_repo(
        &report,
        &args.out,
        &args.comparison.repo,
        &source_repo,
        args.config.as_deref(),
        EmitMode::Review { terminal },
    )?;
    tracing::info!(run = %r.run_id, recommendation = ?r.recommendation, coverage = ?r.coverage, "review saved");
    Ok(review::exit_code(args.exit_policy, r))
}

/// A project review runs the free checks only, whatever `default_models` says.
fn project_models(models: Option<&ModelSelection>) -> anyhow::Result<ModelSelection> {
    match models {
        None | Some(ModelSelection::Fake) => Ok(ModelSelection::Fake),
        Some(_) => Err(Failure::invalid(
            "--project runs without models for now: pass --models fake or leave --models out",
        )
        .into()),
    }
}

/// A review over this many micro-USD asks first on a terminal unless the config says otherwise.
pub(crate) const CONFIRM_ABOVE: MicroUsd = MicroUsd(100_000);

/// `--estimate` stops before the first model call; a run on a terminal whose upper bound is over
/// `confirm_above_micro_usd` asks first, unless `--yes`; without a terminal it never asks.
fn gate(args: &ReviewArguments) -> anyhow::Result<review::Gate> {
    if args.cost.estimate {
        return Ok(review::Gate::Estimate);
    }

    if args.cost.yes || !prompt::interactive() {
        return Ok(review::Gate::Run);
    }

    let path = config::local_path(args.config.as_deref())?;
    let above = config::server(path.as_deref())?
        .confirm_above_micro_usd
        .unwrap_or(CONFIRM_ABOVE);
    Ok(review::Gate::Confirm { above, ask })
}

/// Shows the estimate on the terminal and reads a yes; an estimate that cannot be shown is a no.
fn ask(estimate: &review::Estimate) -> bool {
    prompt::confirm(&format!(
        "{}Run the review?",
        review::estimate_text(estimate)
    ))
}

fn terminal_summary(out: &ReportOutput, stdout_is_tty: bool) -> bool {
    out.output.is_none() && out.format.is_none() && stdout_is_tty
}

/// What a local `sych review` asks of the pipeline: its flags, the rest at their defaults.
fn request(args: &ReviewArguments, resolved: target::ResolvedTarget) -> review::Request {
    let (intent, target_meta, remote_repository, target_ref, head_ref) = match resolved.remote {
        Some(remote) => (
            remote.intent,
            Some(remote.target),
            Some(remote.repository),
            remote.target_ref,
            remote.head_ref,
        ),
        None => (None, None, None, None, None),
    };
    review::Request {
        config: args.config.clone(),
        fake_responses: args.fake_responses.clone(),
        policy_ref: args.policy_ref.clone(),
        semantic: args.semantic,
        ci_facts: args.ci_facts.clone(),
        ci_manifest: args.ci_manifest.clone(),
        checks: args.checks.clone(),
        intent_file: args.intent_file.clone(),
        intent,
        target: target_meta,
        remote_repository,
        target_ref,
        head_ref,
        schema_lint: args.schema_lint,
        db_dsn: args.db_dsn.clone(),
        db_model_manifest: args.db_model_manifest.clone(),
        depth: args.depth.map(Into::into),
        budget_override: (args.max_cost_micro_usd.is_some() || args.max_attempts.is_some()).then(
            || RoutingBudget {
                max_cost_micro_usd: args.max_cost_micro_usd.map(MicroUsd),
                max_attempts: args.max_attempts,
                ..RoutingBudget::default()
            },
        ),
        parent: match (args.parent, args.fresh) {
            (Some(run), _) => review::Parent::Run(run),
            (None, true) => review::Parent::None,
            (None, false) => review::Parent::Latest,
        },
        ..review::Request::new(resolved.comparison, args.models.clone())
    }
}

/// `github:CONNECTION:OWNER/REPO:NUMBER` → its parts.
fn parse(change: &str) -> Option<(&str, &str, u64)> {
    let rest = change.strip_prefix("github:")?;
    let (connection, rest) = rest.split_once(':')?;
    let (repo, number) = rest.rsplit_once(':')?;
    Some((connection, repo, number.parse().ok()?))
}

/// Reviews a provider change at its current state through the server pipeline, in process;
/// nothing is published.
fn change_review(
    args: &ReviewArguments,
    change: &str,
    stdout_is_tty: bool,
) -> anyhow::Result<ExitCode> {
    let (connection, repo, number) = parse(change)
        .ok_or_else(|| Failure::invalid("--change is github:CONNECTION:OWNER/REPO:NUMBER"))?;
    // Only the result comes back from the server path; source-backed formats read a saved run.
    if args.out.fixes_patch.is_some()
        || args.out.out_dir.is_some()
        || args.out.open
        || matches!(
            args.out.format,
            Some(ReportFormat::Markdown | ReportFormat::Html | ReportFormat::ReportView)
        )
    {
        return Err(Failure::invalid(
            "--change writes json or sarif; use `sych show` with the pinned repository for source and fixes",
        )
        .into());
    }

    let path = args
        .config
        .as_deref()
        .ok_or_else(|| Failure::invalid("--change needs --config"))?;
    let server = config::server(Some(path))?;
    let models = ModelSelection::for_review(args.models.as_ref(), server.default_models.as_deref());
    validate_change_models(path, &server, &models)?;
    let store = store_config(Some(path), &server)?;
    let conns = connections(&server)?;
    let result = block_on(async {
        let storage = Storage::open(&store).await?;
        let app = Arc::new(App::local(storage, store.artifacts.clone()));
        let engine = engine(
            Arc::clone(&app),
            conns,
            EngineConfig {
                config: path,
                server: &server,
                store: store.clone(),
                models,
                semantic: args.semantic,
            },
        );
        let run = engine
            .request_review(
                connection,
                repo,
                number,
                "cli",
                false,
                false,
                args.checks.clone(),
            )
            .await
            .map_err(map_request_error)?;
        let tenant = run.partition.tenant_id.clone();
        // A run waiting for CI is released until its deadline; poll until it is terminal.
        loop {
            let (state, ..) = app.storage.run_row(&tenant, &run.id.to_string()).await?;
            if !matches!(state.as_str(), "QUEUED" | "WAITING_EVIDENCE" | "RUNNING") {
                break;
            }

            if !engine.work_once().await? {
                time::sleep(Duration::from_secs(1)).await;
            }
        }
        app.storage
            .load_result(&tenant, run.id)
            .await
            .context("the run ended without a result")
    })??;
    let path = args.out.output.as_deref();
    if terminal_summary(&args.out, stdout_is_tty) {
        emit(&render::summary(&result, SnapshotHeadKind::Committed), None)?;
    } else if matches!(args.out.format, Some(ReportFormat::Sarif)) {
        emit_json(&render_sarif::sarif(&result), path)?;
    } else {
        emit_json(&result, path)?;
    }

    Ok(review::exit_code(args.exit_policy, &result))
}

fn validate_change_models(
    config: &Path,
    server: &ServerConfig,
    models: &ModelSelection,
) -> anyhow::Result<()> {
    let selected = match models {
        ModelSelection::Fake => return Ok(()),
        ModelSelection::Roles => None,
        ModelSelection::Profile(name) => Some(name.as_str()),
    };
    let mode = match server.mode {
        Mode::Personal => RunMode::PersonalService,
        Mode::Corporate => RunMode::Corporate,
    };
    backend::routing(config, server, selected, false, mode).map_err(|e| match e {
        ResolveError::Invalid(e) => Failure::invalid(redact(&e)),
        ResolveError::Credentials(e) => Failure::permission(e),
    })?;
    Ok(())
}

fn map_request_error(err: RequestError) -> Failure {
    match err {
        RequestError::NotFound(m) | RequestError::Refused(m) => Failure::invalid(m),
        RequestError::Scm(e) if e.kind == ScmErrorKind::Unauthorized => Failure::permission(e),
        RequestError::Scm(e) => Failure::no_result(e),
        RequestError::Storage(e) => Failure::no_result(e),
    }
}
