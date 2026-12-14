//! `sych config bootstrap`: a first `.sych/` policy from the repository's `HEAD` commit, printed
//! and with `--write` written. The static pass always runs; with a model, one call reads the
//! agent and contributor docs.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::process::ExitCode;

use sych_adapters::git::{Git, MAX_POLICY_FILE_BYTES, head_files, read_file};
use sych_adapters::lint::inventory;
use sych_core::RepoPath;
use sych_core::bootstrap::{
    self, BootstrapAnswer, Detected, Doc, LintRule, MAX_DOC_BYTES, MAX_DOCS_BYTES,
};
use sych_core::config::{POLICY_DIR, PolicySettings, REPO_CONFIG_FILE, ServerConfig};
use sych_core::model::{Limits, Purpose};
use sych_storage::Storage;

use super::prompt;
use super::review::CONFIRM_ABOVE;
use crate::args::{ConfigBootstrapArguments, ModelSelection};
use crate::config;
use crate::errors::Failure;
use crate::oneoff::OneOff;
use crate::review::{LeftOut, estimate_text, one_call};
use crate::storage::{block_on, review_store_config};

/// Bytes of one linter configuration read.
const MAX_CONFIG_BYTES: u64 = 256 * 1024;
/// Linter configurations read at most.
const MAX_CONFIGS: usize = 64;
/// Linter rules kept for the prompt and the duplicate check.
const MAX_LINT_RULES: usize = 300;
/// Linter rules listed on stderr.
const SHOWN_LINT_RULES: usize = 20;

/// What `HEAD` holds for the bootstrap.
struct Head {
    commit: String,
    detected: Detected,
    docs: Vec<Doc>,
    left_out: Vec<LeftOut>,
    inventory: Vec<LintRule>,
}

fn read_head(repo: &Path) -> anyhow::Result<Head> {
    let git = Git::open(repo)?;
    let (commit, files) = head_files(&git)?;
    let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    let detected = bootstrap::detect(&paths);
    let mut inventory = Vec::new();
    for f in (files.iter())
        .filter(|f| inventory::is_config(&f.path) && f.size <= MAX_CONFIG_BYTES)
        .take(MAX_CONFIGS)
    {
        let text = read_file(&git, f)?;
        inventory.extend(inventory::rules(&f.path, &String::from_utf8_lossy(&text)));
    }
    // shortcut: a repository past this many enabled rules keeps the first ones in path order;
    // group them by tool if that ever drops ones that matter.
    inventory.truncate(MAX_LINT_RULES);

    let mut ranked: Vec<_> = (files.iter())
        .filter_map(|f| Some((bootstrap::doc_rank(&f.path)?, f)))
        .collect();
    ranked.sort_by(|a, b| (a.0, &a.1.path).cmp(&(b.0, &b.1.path)));
    let (mut docs, mut left_out) = (Vec::new(), Vec::new());
    let left = |path: &str, reason: &str| LeftOut {
        path: path.to_owned(),
        reason: reason.to_owned(),
    };
    let max_doc_label = format!("larger than {} KiB", MAX_POLICY_FILE_BYTES / 1024);
    for (_, f) in ranked {
        if f.size > MAX_POLICY_FILE_BYTES {
            left_out.push(left(&f.path, &max_doc_label));
            continue;
        }

        match Doc::new(&f.path, &read_file(&git, f)?) {
            Some(doc) if doc.lines() > 0 => docs.push(doc),
            Some(doc) if doc.truncated => left_out.push(left(
                &f.path,
                &format!("first line larger than {} KiB", MAX_DOC_BYTES / 1024),
            )),
            Some(_) => left_out.push(left(&f.path, "empty")),
            None => left_out.push(left(&f.path, "not UTF-8")),
        }
    }
    let (docs, over) = bootstrap::fit(docs);
    let reason = format!("past the {} KiB of documents sent", MAX_DOCS_BYTES / 1024);
    left_out.extend(over.iter().map(|path| left(path, &reason)));
    Ok(Head {
        commit,
        detected,
        docs,
        left_out,
        inventory,
    })
}

/// The static facts and what is sent, on stderr.
fn describe(head: &Head) {
    eprintln!("HEAD {}:", head.commit);
    for (profile, path) in &head.detected.profiles {
        if let Some(path) = path {
            let name = serde_json::to_value(profile).unwrap_or_default();
            eprintln!("  profile {}: {path}", name.as_str().unwrap_or_default());
        }
    }
    for (glob, path) in &head.detected.fixture_paths {
        eprintln!("  test data {glob}: {path}");
    }
    if let Some(path) = &head.detected.sql_migration {
        eprintln!("  SQL migrations: {path}");
    }

    eprintln!("  linter rules already enforced: {}", head.inventory.len());
    for r in head.inventory.iter().take(SHOWN_LINT_RULES) {
        eprintln!("    {} ({}, {})", r.name, r.level, r.source);
    }
    if head.inventory.len() > SHOWN_LINT_RULES {
        eprintln!("    …");
    }

    for doc in &head.docs {
        eprintln!("  document {}: {} lines", doc.path, doc.lines());
    }
    for gap in &head.left_out {
        eprintln!("  left out {}: {}", gap.path, gap.reason);
    }
}

/// The model's answer of the config at `path`; `None` when no call is made, and with
/// `--estimate`, which prints what the call may cost instead.
fn ask_model(
    args: &ConfigBootstrapArguments,
    (path, server): (Option<&Path>, &ServerConfig),
    models: &ModelSelection,
    head: &Head,
) -> anyhow::Result<Option<BootstrapAnswer>> {
    let skipped = match models {
        ModelSelection::Fake => Some("--models fake runs the static pass only"),
        _ if head.docs.is_empty() => Some("no agent or contributor docs at HEAD"),
        _ => None,
    };
    if let Some(why) = skipped {
        if args.cost.estimate {
            println!("Estimate: no model call ({why}).");
        } else {
            eprintln!("{why}; no model was called.");
        }

        return Ok(None);
    }

    let path = path.ok_or_else(|| {
        Failure::invalid("config bootstrap needs --config or a user config with model profiles")
    })?;
    let oneoff = OneOff::new(
        path,
        server,
        models,
        Purpose::ConfigBootstrap,
        "config-bootstrap",
    )?;
    let budget = Limits::new(&server.budgets, Purpose::ConfigBootstrap).run;
    let units = (head.docs.iter())
        .map(|d| format!("{} ({} lines)", d.path, d.lines()))
        .collect();
    let estimate = one_call(
        &oneoff.routing,
        ("config_bootstrap", &budget),
        "config bootstrap",
        units,
        head.left_out.clone(),
    );
    if args.cost.estimate {
        print!("{}", estimate_text(&estimate));
        return Ok(None);
    }

    let above = server.confirm_above_micro_usd.unwrap_or(CONFIRM_ABOVE);
    if !args.cost.yes
        && prompt::interactive()
        && estimate.above(above)
        && !prompt::confirm(&format!("{}Make the call?", estimate_text(&estimate)))
    {
        return Err(Failure::Cancelled("not confirmed; no model was called".into()).into());
    }

    let request = bootstrap::prompt(&head.docs, &head.inventory, &head.detected);
    let store = review_store_config(path, server)?;
    let answer = block_on(async {
        // Like a probe, the call migrates a `SQLite` store it is the first to use.
        let storage = Storage::open_local(&store).await?;
        let called =
            (oneoff.structured::<BootstrapAnswer>(&storage, &request, "config_bootstrap")).await?;
        called.value.map_err(|e| {
            anyhow::Error::from(Failure::no_result(format!(
                "no usable answer from the model (run {}): {e:?}",
                called.run_id
            )))
        })
    })??;
    Ok(Some(answer))
}

/// Writes `files` under `repo`; one that exists is replaced only with `force`, and a symlink is
/// never followed.
fn write(repo: &Path, files: &[(RepoPath, String)], force: bool) -> anyhow::Result<()> {
    let dir = repo.join(POLICY_DIR);
    if fs::symlink_metadata(&dir).is_ok_and(|m| !m.is_dir()) {
        return Err(Failure::invalid(format!("{} is not a directory", dir.display())).into());
    }

    for (path, _) in files {
        let target = repo.join(path.as_str());
        if let Ok(meta) = fs::symlink_metadata(&target) {
            if meta.file_type().is_symlink() {
                return Err(Failure::invalid(format!("{path} is a symlink; not followed")).into());
            }

            if meta.is_dir() {
                return Err(Failure::invalid(format!("{path} is a directory")).into());
            }
        }
    }
    fs::create_dir_all(&dir)
        .map_err(|err| Failure::no_result(format!("cannot create {}: {err}", dir.display())))?;
    for (path, text) in files {
        let target = repo.join(path.as_str());

        let mut options = OpenOptions::new();
        options.write(true);
        if force {
            options.create(true).truncate(true);
        } else {
            options.create_new(true);
        }

        (options.open(&target))
            .and_then(|mut f| f.write_all(text.as_bytes()))
            .map_err(|err| match err.kind() {
                ErrorKind::AlreadyExists => {
                    Failure::invalid(format!("{path} exists; --force replaces it"))
                }
                _ => Failure::no_result(format!("cannot write {}: {err}", target.display())),
            })?;
        eprintln!("wrote {path}");
    }
    Ok(())
}

/// Prints the generated `.sych/` files; `--write` writes them, and replaces existing ones only
/// with `--force`, checked before any model call.
pub fn run(args: &ConfigBootstrapArguments) -> anyhow::Result<ExitCode> {
    let config = config::local_path(args.config.as_deref())?;
    let server = config::server(config.as_deref())?;
    let models = ModelSelection::for_review(args.models.as_ref(), server.default_models.as_deref());
    let policy = PolicySettings::default();
    let targets = [
        REPO_CONFIG_FILE,
        policy.rules_file.as_str(),
        policy.effects_file.as_str(),
        policy.deployment_file.as_str(),
    ];
    let dir = args.repo.join(POLICY_DIR);
    if args.write && fs::symlink_metadata(&dir).is_ok_and(|m| !m.is_dir()) {
        return Err(Failure::invalid(format!("{} is not a directory", dir.display())).into());
    }

    let mut existing = Vec::new();
    for target in targets {
        if let Ok(meta) = fs::symlink_metadata(args.repo.join(target)) {
            if args.write && meta.file_type().is_symlink() {
                return Err(
                    Failure::invalid(format!("{target} is a symlink; not followed")).into(),
                );
            }

            if args.write && meta.is_dir() {
                return Err(Failure::invalid(format!("{target} is a directory")).into());
            }

            existing.push(target);
        }
    }
    if args.write && !args.force && !existing.is_empty() {
        return Err(Failure::invalid(format!(
            "{} already exist; --force replaces them",
            existing.join(", ")
        ))
        .into());
    }

    let base = config::read_policy_dir(&args.repo)
        .map_err(|err| Failure::invalid(format!("cannot read {POLICY_DIR}: {err}")))?;
    let head = read_head(&args.repo)?;
    describe(&head);
    let answer = ask_model(args, (config.as_deref(), &server), &models, &head)?;
    if args.cost.estimate {
        return Ok(ExitCode::SUCCESS);
    }

    let generated = bootstrap::propose(
        &head.commit,
        &head.detected,
        &head.docs,
        &head.inventory,
        answer.as_ref(),
        &base,
        &server,
    )
    .map_err(|errors| {
        eprintln!("The generated policy does not validate with the working tree's {POLICY_DIR}:");
        Failure::config(&errors)
    })?;
    for accepted in &generated.accepted {
        eprintln!("proposed: {accepted}");
    }
    for rejected in &generated.rejected {
        eprintln!("left out: {rejected}");
    }
    for (path, text) in &generated.files {
        if existing.contains(&path.as_str()) && !args.write {
            eprintln!("{path} exists; --write --force replaces it");
        }

        println!("==> {path} <==");
        print!("{text}");
    }
    if args.write {
        write(&args.repo, &generated.files, args.force)?;
    }

    Ok(ExitCode::SUCCESS)
}
