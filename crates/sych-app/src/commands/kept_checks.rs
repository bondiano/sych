//! Operator CLI subcommands for managing persistent kept regression checks (`#362`).

use std::process::ExitCode;

use anyhow::Error;
use sych_core::config::ApiRole;
use sych_core::kept_checks::KeptCheckState;
use sych_core::{FindingId, KeptCheckId, RunId, Timestamp};
use sych_storage::{SaveKeptCheckOutcome, Storage, Visibility};

use crate::args::{KeptChecksKeepArguments, KeptChecksListArguments, KeptChecksRetireArguments};
use crate::config;
use crate::errors::Failure;
use crate::server::build::caller;
use crate::server::kept_checks::{KeepTarget, persist_kept_finding};
use crate::storage::{block_on, store_config};

pub fn list(args: &KeptChecksListArguments) -> anyhow::Result<ExitCode> {
    let server = config::server(Some(&args.config))?;
    let client = caller(&server, &args.actor, ApiRole::Reader)?;
    let store = store_config(Some(&args.config), &server)?;
    let state = args.state.as_deref().and_then(KeptCheckState::parse_stored);
    let repo_id = args.repository;
    let tenant_id = client.tenant_id.clone();

    let items = block_on(async move {
        let storage = Storage::open(&store).await?;
        let vis = Visibility {
            tenant_id: &tenant_id,
            repositories: None,
        };
        storage.list_kept_checks(vis, repo_id, state).await
    })??;

    for check in &items {
        let pr = check
            .source_change_number
            .map_or_else(|| "-".into(), |n| format!("#{n}"));
        println!(
            "{}  {}  profile={}  pr={}  finding={}  scope=[{}]  {}",
            check.check_id,
            check.state.as_str(),
            check.profile_name,
            pr,
            check.source_finding_id,
            check.scope_paths.join(","),
            check.title
        );
    }
    Ok(ExitCode::SUCCESS)
}

pub fn keep(args: &KeptChecksKeepArguments) -> anyhow::Result<ExitCode> {
    let server = config::server(Some(&args.config))?;
    let client = caller(&server, &args.actor, ApiRole::Maintainer)?;
    let store = store_config(Some(&args.config), &server)?;
    let run_id: RunId = args
        .run
        .parse()
        .map(RunId)
        .map_err(|_| Failure::invalid(format!("`{}` is not a valid run UUID", args.run)))?;
    let finding_id: FindingId =
        args.finding.parse().map(FindingId).map_err(|_| {
            Failure::invalid(format!("`{}` is not a valid finding UUID", args.finding))
        })?;
    let repo_id = args.repository;
    let scope_override = args.scope_paths.clone();
    let actor = client.name.clone();
    let tenant_id = client.tenant_id.clone();
    let execution = server.execution.clone();
    let now = Timestamp::now();

    let (check, outcome) = block_on(async move {
        let storage = Storage::open(&store).await?;
        let run = storage
            .run_view(&tenant_id, &run_id.to_string())
            .await?
            .ok_or_else(|| Failure::invalid(format!("run `{run_id}` not found")))?;
        let change = storage.change(run.change_id).await?;
        if change.repository_id != repo_id {
            return Err(Error::from(Failure::invalid(format!(
                "run `{run_id}` does not belong to repository {repo_id}"
            ))));
        }

        persist_kept_finding(
            &storage,
            &execution,
            &KeepTarget {
                tenant_id: &tenant_id,
                repository_id: repo_id,
                access_scope: &change.partition.access_scope,
                source_change_id: Some(change.id),
                source_change_number: Some(change.number),
                run_id,
                finding_id,
                scope_override: &scope_override,
                actor: &actor,
                now,
            },
        )
        .await
        .map_err(|why| anyhow::Error::from(Failure::invalid(why)))
    })??;

    let verb = match outcome {
        SaveKeptCheckOutcome::Created => "created",
        SaveKeptCheckOutcome::Deduplicated => "deduplicated",
    };
    println!(
        "{verb} kept check {} (profile={}, scope=[{}])",
        check.check_id,
        check.profile_name,
        check.scope_paths.join(",")
    );
    Ok(ExitCode::SUCCESS)
}

pub fn retire(args: &KeptChecksRetireArguments) -> anyhow::Result<ExitCode> {
    if args.reason.trim().is_empty() {
        return Err(Failure::invalid("retire --reason must not be empty").into());
    }

    let server = config::server(Some(&args.config))?;
    let client = caller(&server, &args.actor, ApiRole::Maintainer)?;
    let store = store_config(Some(&args.config), &server)?;
    let check_id: KeptCheckId = args
        .check
        .parse()
        .map(KeptCheckId)
        .map_err(|_| Failure::invalid(format!("`{}` is not a valid check UUID", args.check)))?;
    let actor = client.name.clone();
    let tenant_id = client.tenant_id.clone();
    let reason = args.reason.trim().to_owned();
    let now = Timestamp::now();

    let outcome = block_on(async move {
        let storage = Storage::open(&store).await?;
        let vis = Visibility {
            tenant_id: &tenant_id,
            repositories: None,
        };
        storage
            .retire_kept_check(vis, check_id, &actor, &reason, now)
            .await
    })??;

    let Some(outcome) = outcome else {
        return Err(Failure::invalid(format!("kept check `{check_id}` not found")).into());
    };
    if outcome.already_retired {
        println!("kept check {} is already RETIRED", outcome.check_id);
    } else {
        println!("retired kept check {}", outcome.check_id);
    }

    Ok(ExitCode::SUCCESS)
}
