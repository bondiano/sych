//! `sych setup`: the user config for one model, then a check of it with one call. On a terminal
//! it asks for what the flags leave out; without one a missing value is a usage error. Only
//! environment variable names are written, never their values.

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::ValueEnum;
use sych_adapters::siwc::auth::REDIRECT_PORT;
use sych_core::Timestamp;
use sych_core::config::{Adapter, EnvName, Profile, ServerConfig};
use sych_core::model::{PriceCard, PriceCatalog};

use crate::args::{AuthChatgptArguments, SetupArguments, SetupProvider};
use crate::commands::{auth_chatgpt, prompt};
use crate::config::{self, PERSONAL_EXAMPLE, PERSONAL_PRICES};
use crate::errors::Failure;
use crate::probe;

mod render;

use render::{Answers, catalog, kind, render};

/// A flag's value, or the answer to `question` on a terminal; without one a missing value is a
/// usage error. A rejected answer is not echoed: it may be a pasted secret.
fn ask<T>(
    value: Option<T>,
    flag: &str,
    question: &str,
    parse: impl Fn(&str) -> Option<T>,
) -> anyhow::Result<T> {
    if let Some(value) = value {
        return Ok(value);
    }

    if !prompt::interactive() {
        return Err(Failure::invalid(format!("{flag} is required without a terminal")).into());
    }

    prompt::line(&format!("{question}: "))
        .and_then(|answer| parse(&answer))
        .ok_or_else(|| Failure::invalid(format!("no valid {flag} was given")).into())
}

fn text(answer: &str) -> Option<String> {
    (!answer.is_empty()).then(|| answer.to_owned())
}

fn micro_usd(answer: &str) -> Option<u64> {
    answer.parse().ok()
}

/// The personal example's `OpenRouter` profile of `model`: upstreams and reasoning effort.
fn known_route(model: &str) -> Option<Profile> {
    let models = ServerConfig::parse("sych.yaml", PERSONAL_EXAMPLE)
        .ok()?
        .models;
    models.profiles.into_values().find(|p| {
        p.model.as_deref() == Some(model)
            && models
                .providers
                .get(&p.provider)
                .is_some_and(|p| p.adapter == Adapter::Openrouter)
    })
}

/// The personal example's price card of `model`, with its catalog revision.
fn known_card(model: &str) -> Option<(PriceCard, String)> {
    let catalog = PriceCatalog::parse("prices.json", PERSONAL_PRICES).ok()?;
    Some((*catalog.prices.get(model)?, catalog.revision))
}

/// A metered model's card and its revision: entered, the example's, or zero for a local server.
fn price(
    args: &SetupArguments,
    provider: SetupProvider,
    model: &str,
) -> anyhow::Result<(PriceCard, String)> {
    let entered = (args.input_price, args.output_price);
    let revision = format!("setup-{}", Timestamp::now().strftime("%Y-%m-%d"));
    if entered == (None, None) {
        if provider == SetupProvider::Local {
            let zero = PriceCard {
                input_per_mtok: 0,
                output_per_mtok: 0,
            };
            return Ok((zero, revision));
        }

        if let Some(known) = known_card(model) {
            return Ok(known);
        }
    }

    let per_mtok = "in micro-USD per million tokens (1000000 = $1)";
    let card = PriceCard {
        input_per_mtok: ask(
            entered.0,
            "--input-price",
            &format!("Input price {per_mtok}"),
            micro_usd,
        )?,
        output_per_mtok: ask(
            entered.1,
            "--output-price",
            &format!("Output price {per_mtok}"),
            micro_usd,
        )?,
    };
    Ok((card, revision))
}

fn answers(args: &SetupArguments) -> anyhow::Result<Answers> {
    let provider = ask(
        args.provider,
        "--provider",
        "Provider (openrouter, opencode-go, chatgpt, glm, local)",
        |answer| SetupProvider::from_str(answer, true).ok(),
    )?;
    let kind = kind(provider);
    let endpoint = match (kind.endpoint, &args.endpoint) {
        (Some(pinned), None) => pinned.to_owned(),
        (Some(_), Some(_)) => {
            return Err(Failure::invalid(
                "--endpoint is only for --provider local; the other endpoints are fixed",
            )
            .into());
        }
        (None, given) => ask(
            given.clone(),
            "--endpoint",
            "Base URL of the local server (Ollama: http://127.0.0.1:11434/v1)",
            text,
        )?,
    };
    let model = ask(
        args.model.clone().or(kind.model.map(str::to_owned)),
        "--model",
        "Model id",
        text,
    )?;
    // The validator refuses upstreams on any other provider.
    let known = (provider == SetupProvider::Openrouter)
        .then(|| known_route(&model))
        .flatten();
    let upstreams = match &known {
        _ if !args.upstreams.is_empty() || provider != SetupProvider::Openrouter => {
            args.upstreams.clone()
        }
        Some(known) => known.upstreams.clone(),
        None => vec![ask(
            None,
            "--upstream",
            "OpenRouter upstream provider slug, such as deepseek",
            text,
        )?],
    };
    let price = if kind.subscription {
        None
    } else {
        Some(price(args, provider, &model)?)
    };
    let monthly_fee = if kind.subscription {
        Some(ask(
            args.monthly_fee,
            "--monthly-fee",
            "Monthly fee of the plan in micro-USD (20000000 = $20)",
            micro_usd,
        )?)
    } else {
        None
    };
    if matches!(provider, SetupProvider::OpencodeGo | SetupProvider::Glm) && !args.yes {
        if !prompt::interactive() {
            return Err(Failure::invalid(
                "--yes is required without a terminal: it confirms that extra usage is off for the plan",
            )
            .into());
        }

        if !prompt::confirm("Is extra usage off for this plan in the provider console?") {
            return Err(Failure::invalid(
                "turn extra usage off in the provider console first; Sych never turns it on",
            )
            .into());
        }
    }

    Ok(Answers {
        provider,
        key_env: args.key_env.clone().or_else(|| {
            kind.key_env
                .and_then(|n| EnvName::try_from(n.to_owned()).ok())
        }),
        kind,
        endpoint,
        model,
        upstreams,
        reasoning_effort: known.and_then(|k| k.reasoning_effort),
        price,
        monthly_fee,
    })
}

/// Copies `path` to `<path>.bak-<unix seconds>`; an existing backup is never replaced.
fn backup(path: &Path) -> anyhow::Result<PathBuf> {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".bak-{}", Timestamp::now().as_second()));
    let backup = path.with_file_name(name);
    let copy =
        File::open(path).and_then(|mut from| io::copy(&mut from, &mut File::create_new(&backup)?));
    copy.map_err(|err| {
        Failure::no_result(format!(
            "cannot back up {} to {}: {err}",
            path.display(),
            backup.display()
        ))
    })?;
    Ok(backup)
}

fn write(path: &Path, text: &str, force: bool) -> anyhow::Result<()> {
    let mut options = OpenOptions::new();
    if force {
        options.write(true).create(true).truncate(true);
    } else {
        options.write(true).create_new(true);
    }

    options
        .open(path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|err| {
            let message = format!("cannot write {}: {err}", path.display());
            match err.kind() {
                ErrorKind::AlreadyExists => Failure::invalid(message),
                _ => Failure::no_result(message),
            }
            .into()
        })
}

/// Writes the config and its catalog: an existing file only with `force`, after a backup.
fn save(files: &[(PathBuf, String)], force: bool) -> anyhow::Result<()> {
    let existing: Vec<&Path> = files
        .iter()
        .map(|(path, _)| path.as_path())
        .filter(|path| path.symlink_metadata().is_ok())
        .collect();
    if !force && let Some(path) = existing.first() {
        return Err(Failure::invalid(format!(
            "{} exists and was not overwritten; `sych setup --force` replaces it and keeps a backup",
            path.display()
        ))
        .into());
    }

    for path in existing {
        eprintln!("Kept {} as {}.", path.display(), backup(path)?.display());
    }
    // The catalog first: the config never names a catalog that is not there.
    for (path, text) in files.iter().rev() {
        write(path, text, force)?;
    }

    Ok(())
}

/// Signs in on a terminal when the token file is named but missing.
fn chatgpt(config: &Path, provider: &str, env: &EnvName, auth: &str) -> anyhow::Result<()> {
    let Some(token) = env::var_os(env.as_str()) else {
        return Ok(());
    };
    if Path::new(&token).exists() {
        eprintln!("Signed in already; `{auth}` signs in again.");
    } else if prompt::interactive() {
        // A failed sign-in is an error; success has no other exit code.
        let _ = auth_chatgpt::run(&AuthChatgptArguments {
            config: config.to_owned(),
            provider: provider.to_owned(),
            port: REDIRECT_PORT,
        })?;
    }

    Ok(())
}

pub fn run(args: &SetupArguments) -> anyhow::Result<ExitCode> {
    let path = config::user_path()
        .ok_or_else(|| Failure::invalid("cannot locate the user config directory"))?;
    let a = answers(args)?;
    let yaml = render(&a);
    let server = config::effective_text(&path, &yaml)?.server;
    let name = a.kind.name;
    if a.provider == SetupProvider::Local && !server.models.providers[name].is_loopback_http() {
        return Err(Failure::invalid(
            "--endpoint must be a loopback http:// URL: a local server keeps the code on this machine",
        )
        .into());
    }

    let dir = path.parent().unwrap_or(Path::new("."));
    let mut files = vec![(path.clone(), yaml)];
    if let Some(price) = &a.price {
        files.push((dir.join("prices.json"), catalog(&a.model, price)?));
    }

    fs::create_dir_all(dir)
        .map_err(|e| Failure::no_result(format!("cannot create {}: {e}", dir.display())))?;
    save(&files, args.force)?;
    eprintln!(
        "Wrote {}: profile `{name}` ({}) for every role and a bare `sych review`.",
        path.display(),
        a.model
    );

    let config = path.display();
    let auth = format!("sych auth chatgpt --config {config} --provider {name}");
    let mut todo: Vec<String> = server
        .env_refs()
        .into_iter()
        .filter(|(_, env)| env::var_os(env.as_str()).is_none())
        .map(|(key, env)| format!("set {} ({key})", env.as_str()))
        .collect();
    if a.provider == SetupProvider::Chatgpt
        && let Some(env) = &a.key_env
    {
        chatgpt(&path, name, env, &auth)?;
        if !env::var_os(env.as_str()).is_some_and(|token| Path::new(&token).exists()) {
            todo.push(format!(
                "sign in with `{auth}` ({} names the token file, outside any repository)",
                env.as_str()
            ));
        }
    }

    let check = format!("sych doctor --config {config} --probe-model {name}");
    if !todo.is_empty() {
        eprintln!(
            "Before the first review: {}. Then, in a repository, check the model with one call \
             (`{check}`) and run `sych review`.",
            todo.join("; ")
        );
        return Ok(ExitCode::SUCCESS);
    }

    eprintln!("Checking the model makes one model call (`{check}`).");
    if !(args.yes || prompt::interactive() && prompt::confirm("Check it now?")) {
        eprintln!("Not checked. Next, in a repository: `sych review`.");
        return Ok(ExitCode::SUCCESS);
    }

    let code = probe::probe(&path, &server, name)?;
    if code == ExitCode::SUCCESS {
        eprintln!("The model answered. Next, in a repository: `sych review`.");
    }

    Ok(code)
}
