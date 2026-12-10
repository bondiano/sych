use std::fs;
use std::process::ExitCode;

use sych_core::Timestamp;
use sych_core::config::POLICY_DIR;
use sych_core::learn::{self, Cluster, LearnAnswer};
use sych_core::model::Purpose;
use sych_storage::{BoundRepository, Storage};

use crate::args::{ConfigLearnArguments, ModelSelection};
use crate::config;
use crate::errors::Failure;
use crate::oneoff::OneOff;
use crate::storage::{block_on, load_local_store_config};

const DAY: i64 = 86_400;

fn pick(all: Vec<BoundRepository>, named: Option<&str>) -> anyhow::Result<BoundRepository> {
    let listed: Vec<String> = all.iter().map(|r| r.full_name.clone()).collect();
    let mut found: Vec<BoundRepository> = all
        .into_iter()
        .filter(|r| named.is_none_or(|n| r.full_name.eq_ignore_ascii_case(n)))
        .collect();
    match (found.len(), named) {
        (1, _) => Ok(found.remove(0)),
        (0, Some(n)) => Err(Failure::invalid(format!("the store holds no repository {n}")).into()),
        (0, None) => Err(Failure::invalid(
            "the store holds no reviewed repository: settled findings live in the server's store \
             (pass the server's --config)",
        )
        .into()),
        _ => Err(Failure::invalid(format!(
            "the store holds several repositories ({}); pick one with --repository",
            listed.join(", ")
        ))
        .into()),
    }
}

fn describe(c: &Cluster) -> String {
    let words: Vec<&str> = c.words.iter().map(String::as_str).collect();
    format!(
        "{} {:?} under {} ({}): {} findings on {} changes",
        c.id,
        c.category,
        c.glob,
        words.join(" "),
        c.findings.len(),
        c.changes
    )
}

/// Prints the proposed `.sych/` diff of recurring settled findings without a rule; `--write`
/// appends it. No cluster, or `--models fake`, makes no model call.
pub fn run(args: &ConfigLearnArguments) -> anyhow::Result<ExitCode> {
    let config = config::local_path(args.config.as_deref())?;
    let effective = config::effective(config.as_deref(), Some(&args.repo))?;
    let files = config::read_policy_dir(&args.repo)
        .map_err(|err| Failure::invalid(format!("cannot read {POLICY_DIR}: {err}")))?;
    let store = load_local_store_config(args.config.as_deref())?;
    let since = Timestamp::now().as_second() - i64::from(args.since) * DAY;
    let proposal = block_on(async {
        let storage = Storage::open(&store).await?;
        let repository = pick(
            storage.bound_repositories().await?,
            args.repository.as_deref(),
        )?;
        let settled = storage
            .settled_unruled_findings(repository.id, since)
            .await?;
        let clusters = learn::clusters(&settled, args.min_occurrences as usize);
        if clusters.is_empty() {
            eprintln!(
                "No recurring pattern in {}: none of its {} settled findings without a rule in \
                 the last {} days is in a cluster of {} or more on at least two changes. No \
                 model was called.",
                repository.full_name,
                settled.len(),
                args.since,
                args.min_occurrences
            );
            return anyhow::Ok(None);
        }

        eprintln!(
            "Recurring settled findings without a rule in {}:",
            repository.full_name
        );
        for c in &clusters {
            eprintln!("  {}", describe(c));
        }
        if args.models == ModelSelection::Fake {
            eprintln!("--models fake: the clusters only, no model was called.");
            return Ok(None);
        }

        let path = config
            .as_deref()
            .ok_or_else(|| Failure::invalid("config learn needs --config with a model profile"))?;
        let server = &effective.server;
        let oneoff = OneOff::new(
            path,
            server,
            &args.models,
            Purpose::ConfigLearn,
            "config-learn",
        )?;
        let repo = &effective.repository;
        let prompt = learn::prompt(&clusters, &repo.rules, &repo.effects);
        let called = oneoff
            .structured::<LearnAnswer>(&storage, &prompt, "config_learn")
            .await?;
        let answer = called.value.map_err(|e| {
            Failure::no_result(format!(
                "no usable answer from the model (run {}): {e:?}",
                called.run_id
            ))
        })?;
        Ok(Some(learn::propose(
            &files, server, repo, &clusters, &answer,
        )))
    })??;
    let Some(proposal) = proposal else {
        return Ok(ExitCode::SUCCESS);
    };

    for rejected in &proposal.rejected {
        eprintln!("left out: {rejected}");
    }
    for accepted in &proposal.accepted {
        eprintln!("proposed: {accepted}");
    }
    if proposal.files.is_empty() {
        eprintln!("No entry to propose.");
    }

    for file in &proposal.files {
        print!("{}", file.diff());
    }
    if args.write {
        for file in &proposal.files {
            let target = args.repo.join(file.path.as_str());
            if let Some(dir) = target.parent() {
                fs::create_dir_all(dir)?;
            }

            fs::write(&target, &file.after).map_err(|err| {
                Failure::no_result(format!("cannot write {}: {err}", target.display()))
            })?;
            eprintln!("wrote {}", file.path);
        }
    }

    Ok(ExitCode::SUCCESS)
}
