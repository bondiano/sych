//! Pinned linters on the head's changed files: ruff for Python, oxlint for JS/TS (also where no
//! TypeScript backend applies), sqruff for SQL, squawk for PostgreSQL migrations, vacuum for
//! `OpenAPI` and `AsyncAPI` 3 specifications, mago for PHP, jarl for R, clj-kondo for Clojure,
//! actionlint and zizmor for GitHub workflows. Each is a single verified binary that reads source
//! and its own config but never executes repository code: it runs on a materialized head with an
//! empty `PATH` and `HOME`, no network options, and a time bound. `oasdiff` checks `DIFF_BASE` vs
//! `HEAD` `OpenAPI` specifications for breaking changes (see [`oasdiff`]), and `easement` checks the
//! architecture of each project an `easement.yml` roots (see [`easement`]).

pub(crate) mod easement;
mod oasdiff;
pub(crate) mod run;
mod specs;

use std::fs;
use std::path::Path;

use serde_json::json;
use sych_core::{
    BackendStatus, ChangeStatus, CiDiagnostic, CiFacts, CiFormat, LintFacts, Producer,
    SchemaVersion, SourceSide, SourceSnapshotId, canonical_sha256, sha256,
};

use crate::ci;
use crate::git::{LocalSnapshot, SnapshotError};
use crate::sandbox::{self, NOT_ISOLATED};
use crate::semantic::{Options, Resolve};
use crate::tools::{self, ToolError, host_target};

pub(crate) const MAX_WORKSPACE_BLOB_BYTES: u64 = 4 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Sarif,
    /// `actionlint -format '{{json .}}'`.
    ActionlintJson,
    /// `squawk --reporter json`.
    SquawkJson,
}

struct Linter {
    tool: &'static str,
    selects: fn(&LocalSnapshot, &str) -> bool,
    /// Project files the linter reads its configuration from.
    configs: &'static [&'static str],
    format: Format,
    args: &'static [&'static str],
}

fn ext(path: &str, wanted: &[&str]) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, e)| wanted.contains(&e))
}

fn workflow(path: &str) -> bool {
    path.starts_with(".github/workflows/") && ext(path, &["yml", "yaml"])
}

fn action_or_workflow(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    workflow(path)
        || matches!(name, "action.yml" | "action.yaml")
        || matches!(path, ".github/dependabot.yml" | ".github/dependabot.yaml")
}

const LINTERS: [Linter; 10] = [
    Linter {
        tool: "ruff",
        selects: |_, p| ext(p, &["py", "pyi"]),
        configs: &["pyproject.toml", "ruff.toml", ".ruff.toml"],
        format: Format::Sarif,
        args: &[
            "check",
            "--output-format",
            "sarif",
            "--no-cache",
            "--exit-zero",
            "--force-exclude",
        ],
    },
    Linter {
        tool: "oxlint",
        selects: |_, p| ext(p, &["js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts"]),
        configs: &[".oxlintrc.json"],
        format: Format::Sarif,
        args: &["--format", "sarif"],
    },
    Linter {
        tool: "sqruff",
        selects: |_, p| ext(p, &["sql"]),
        configs: &[".sqruff", ".sqlfluff", "pyproject.toml"],
        format: Format::Sarif,
        args: &["lint", "--format", "sarif"],
    },
    Linter {
        tool: "squawk",
        selects: specs::is_postgres_migration,
        configs: &[".squawk.toml"],
        format: Format::SquawkJson,
        args: &["--reporter", "json", "--no-error-on-unmatched-pattern"],
    },
    Linter {
        tool: "vacuum",
        selects: |s, p| specs::spec_kind(s, p).is_some(),
        configs: &specs::VACUUM_CONFIGS,
        format: Format::Sarif,
        args: &[
            "lint",
            "--format",
            "sarif",
            "--no-update-check",
            "--no-banner",
            "--remote=false",
            "--fail-severity",
            "none",
            "--min-score",
            "0",
        ],
    },
    Linter {
        tool: "mago",
        selects: |_, p| ext(p, &["php"]),
        configs: &[
            "mago.toml",
            "mago.yaml",
            "mago.yml",
            "mago.json",
            "mago.dist.toml",
            "mago.dist.yaml",
            "mago.dist.yml",
            "mago.dist.json",
        ],
        format: Format::Sarif,
        // Extension hosts in the project config are unsandboxed processes; `lint` is syntax
        // and style only, `analyze` would need the project's `vendor/`.
        args: &[
            "--no-extensions",
            "--no-version-check",
            "lint",
            "--reporting-format",
            "sarif",
        ],
    },
    Linter {
        tool: "jarl",
        selects: |_, p| ext(p, &["r", "R"]),
        configs: &["jarl.toml", ".jarl.toml"],
        format: Format::Sarif,
        // Package-specific rules would start `Rscript` from the project root; with an empty
        // `PATH` jarl finds no R and skips them.
        args: &["check", "--output-format", "sarif"],
    },
    Linter {
        tool: "clj-kondo",
        selects: |_, p| ext(p, &["clj", "cljs", "cljc"]),
        // The project's `.clj-kondo` is never read: its hooks run repository Clojure.
        configs: &[],
        format: Format::Sarif,
        // `--config-dir` (an empty Sych-owned directory) and `--lint` are added at run time.
        args: &[
            "--repro",
            "--cache",
            "false",
            "--config",
            "{:output {:format :sarif}}",
        ],
    },
    Linter {
        tool: "actionlint",
        selects: |_, p| workflow(p),
        configs: &[".github/actionlint.yaml", ".github/actionlint.yml"],
        format: Format::ActionlintJson,
        // Without these it would run shellcheck and pyflakes found on `PATH`.
        args: &[
            "-no-color",
            "-shellcheck=",
            "-pyflakes=",
            "-format",
            "{{json .}}",
        ],
    },
    Linter {
        tool: "zizmor",
        selects: |_, p| action_or_workflow(p),
        configs: &["zizmor.yml", ".github/zizmor.yml"],
        format: Format::Sarif,
        args: &["--offline", "--format", "sarif"],
    },
];

/// One document per linter with changed files it reads, and one per easement project the diff
/// touches; tool failures are reported inside.
#[tracing::instrument(level = "info", name = "lint", skip_all)]
pub fn collect(snapshot: &LocalSnapshot, options: &Options<'_>) -> Vec<LintFacts> {
    let resolve = options.resolve;
    let changed: Vec<&str> = snapshot
        .manifest
        .files
        .iter()
        .filter(|f| f.status != ChangeStatus::Deleted)
        .filter_map(|f| f.new.as_ref())
        .map(|s| s.path.as_str())
        .collect();
    let wanted: Vec<(&Linter, Vec<&str>)> = LINTERS
        .iter()
        .map(|l| {
            (
                l,
                changed
                    .iter()
                    .copied()
                    .filter(|p| (l.selects)(snapshot, p))
                    .collect(),
            )
        })
        .filter(|(_, files): &(_, Vec<&str>)| !files.is_empty())
        .collect();
    let oasdiff_pairs = oasdiff::pairs(snapshot);
    let projects = easement::projects(snapshot);
    if wanted.is_empty() && oasdiff_pairs.is_empty() && projects.is_empty() {
        return Vec::new();
    }

    let (workspace, scratch) = match (tempfile::tempdir(), tempfile::tempdir()) {
        (Ok(w), Ok(s)) => (w, s),
        (Err(e), _) | (_, Err(e)) => {
            tracing::warn!(%e, "lint skipped: no temporary directory");
            return Vec::new();
        }
    };
    // External tools report canonical paths, including macOS /var -> /private/var.
    let materialized = fs::canonicalize(workspace.path())
        .map_err(|err| SnapshotError::Git(format!("workspace directory: {err}")))
        .and_then(|root| {
            snapshot
                .materialize(SourceSide::Head, &root, MAX_WORKSPACE_BLOB_BYTES)
                .map(|materialized| (root, materialized))
        });
    let mut out: Vec<LintFacts> = wanted
        .into_iter()
        .map(|(linter, files)| {
            let mut facts = lint_facts(snapshot, linter, &files);
            match &materialized {
                Ok((root, m)) => {
                    // Skipped secret, oversized or non-UTF-8 files are not on disk.
                    let present: Vec<&str> = files
                        .iter()
                        .copied()
                        .filter(|f| root.join(f).is_file())
                        .collect();
                    if present.len() < files.len() {
                        facts.limitations.push(format!(
                            "{} changed files not materialized (secret, too large or not text)",
                            files.len() - present.len()
                        ));
                    }

                    if m.over_budget > 0 {
                        facts.limitations.push(format!(
                            "workspace budget spent: {} files not materialized",
                            m.over_budget
                        ));
                    }

                    run_linter(
                        snapshot,
                        linter,
                        &present,
                        root,
                        scratch.path(),
                        resolve,
                        &mut facts,
                    );
                }
                Err(err) => {
                    facts.status = BackendStatus::Failed;
                    facts.limitations.push(format!("workspace: {err}"));
                }
            }
            tracing::info!(linter = linter.tool, status = ?facts.status, diagnostics = facts.diagnostics.len(), "lint facts collected");
            facts
        })
        .collect();
    out.extend(oasdiff::collect(
        snapshot,
        &oasdiff_pairs,
        &materialized,
        scratch.path(),
        resolve,
    ));
    out.extend(easement::collect(
        snapshot,
        &projects,
        &materialized,
        scratch.path(),
        options,
    ));

    out
}

fn lint_facts(snapshot: &LocalSnapshot, linter: &Linter, files: &[&str]) -> LintFacts {
    let version =
        tools::sole_pinned(linter.tool).map_or_else(|_| "unpinned".into(), |t| t.version.clone());
    LintFacts {
        schema_version: SchemaVersion,
        source_snapshot_id: snapshot.snapshot.id.clone(),
        side: SourceSide::Head,
        producer: Producer {
            name: linter.tool.into(),
            version,
            config_hash: canonical_sha256(&json!(linter.args)).ok(),
        },
        status: BackendStatus::Ready,
        files: files.iter().map(|f| (*f).to_owned()).collect(),
        config: Vec::new(),
        diagnostics: Vec::new(),
        introduced: Vec::new(),
        limitations: Vec::new(),
    }
}

fn run_linter(
    snapshot: &LocalSnapshot,
    linter: &Linter,
    files: &[&str],
    root: &Path,
    scratch: &Path,
    resolve: &Resolve<'_>,
    facts: &mut LintFacts,
) {
    if files.is_empty() {
        return;
    }

    let binary = match tools::sole_pinned(linter.tool).and_then(|t| resolve(t, &host_target())) {
        Ok(binary) => binary,
        Err(err) => {
            facts.status = match err {
                ToolError::Unsupported(_) => BackendStatus::Unsupported,
                _ => BackendStatus::Failed,
            };
            facts.limitations.push(err.to_string());
            return;
        }
    };
    facts.config = linter
        .configs
        .iter()
        .filter(|c| root.join(c).is_file())
        .map(|c| (*c).to_owned())
        .collect();
    let tracked = specs::tracked_configs_for(linter.tool, linter.configs, snapshot);
    facts.limitations.extend(changed_config(snapshot, &tracked));

    let mut args: Vec<String> = linter.args.iter().map(|a| (*a).to_owned()).collect();
    if let Err(err) = isolate(
        linter.tool,
        root,
        scratch,
        &mut args,
        &mut facts.config,
        &mut facts.limitations,
    ) {
        facts.status = BackendStatus::Failed;
        facts.limitations.push(format!("{}: {err}", linter.tool));
        return;
    }

    if linter.tool == "vacuum" && !facts.config.is_empty() {
        let extra: Vec<&str> = facts
            .config
            .iter()
            .map(String::as_str)
            .filter(|c| !tracked.contains(c))
            .collect();
        facts.limitations.extend(changed_config(snapshot, &extra));
    }

    append_file_args(linter.tool, root, files, &mut args);
    if !sandbox::isolated() {
        facts.limitations.push(NOT_ISOLATED.into());
    }

    let out = match run::run(&binary, &args, root, scratch, &[], run::TIMEOUT) {
        Ok(out) => out,
        Err(err) => {
            facts.status = BackendStatus::Failed;
            facts.limitations.push(format!("{}: {err}", linter.tool));
            return;
        }
    };
    // Absolute locations become repository paths before parsing.
    let root_text = root.display().to_string();
    let stdout = String::from_utf8_lossy(&out.stdout)
        .replace(&format!("file://{root_text}/"), "")
        .replace(&format!("{root_text}/"), "");
    let parsed = if linter.tool == "vacuum" && !out.status.success() {
        Err(format!("exit status {}", out.status))
    } else {
        match linter.format {
            Format::Sarif => sarif(&stdout, linter.tool),
            Format::ActionlintJson => run::actionlint(&stdout),
            Format::SquawkJson => run::squawk(&stdout, out.status.code()),
        }
    };
    match parsed {
        Ok((diagnostics, limitations)) => {
            facts.limitations.extend(limitations);
            facts.diagnostics = diagnostics
                .into_iter()
                .map(|mut d| {
                    d.code_ref =
                        d.path.parse().ok().and_then(|p| {
                            snapshot.code_ref(SourceSide::Head, &p, d.line, d.line).ok()
                        });
                    d
                })
                .collect();
        }
        Err(err) => {
            facts.status = BackendStatus::Failed;
            let stderr: String = String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(300)
                .collect();
            facts.limitations.push(format!(
                "{} output not readable ({err}): {stderr}",
                linter.tool
            ));
        }
    }
}

fn append_file_args(tool: &str, root: &Path, files: &[&str], args: &mut Vec<String>) {
    if tool == "squawk" {
        // `squawk` expands positional patterns via `glob::glob` in `root` and matches them
        // against `.squawk.toml`'s repository-relative `excluded_paths`; `--` prevents option
        // injection and `specs::escape_glob` keeps metacharacters literal.
        args.push("--".into());
        args.extend(files.iter().map(|f| specs::escape_glob(f)));
    } else {
        // Absolute paths: a repository file named like `--output-file=…` must never become an option.
        args.extend(files.iter().map(|f| root.join(f).display().to_string()));
    }
}

/// The limitation for the declared project `configs` this diff adds, changes or deletes: what
/// the tool then reports is the author's selection.
fn changed_config(snapshot: &LocalSnapshot, configs: &[&str]) -> Option<String> {
    let changed: Vec<&str> = configs
        .iter()
        .copied()
        .filter(|c| {
            snapshot
                .manifest
                .files
                .iter()
                .any(|f| f.new.iter().chain(&f.old).any(|s| s.path.as_str() == *c))
        })
        .collect();
    (!changed.is_empty()).then(|| {
        format!(
            "linter configuration changed in this diff ({}): what it reports is the author's selection",
            changed.join(", ")
        )
    })
}

/// Arguments that keep a linter off project code its configuration would run, each with the
/// limitation it costs.
fn isolate(
    tool: &str,
    root: &Path,
    scratch: &Path,
    args: &mut Vec<String>,
    config: &mut Vec<String>,
    limitations: &mut Vec<String>,
) -> Result<(), String> {
    if tool == "oxlint" && run::oxlint_runs_code(root) {
        let isolated = scratch.join("oxlintrc.json");
        fs::write(&isolated, "{}").map_err(|e| e.to_string())?;
        args.extend([
            "--disable-nested-config".into(),
            "-c".into(),
            isolated.display().to_string(),
        ]);
        config.clear();
        limitations.push(
            "the project's oxlint configuration loads JS plugins or a JS config, which would \
             run repository code: default rules were used instead"
                .into(),
        );
    }

    if tool == "squawk" && !root.join(".squawk.toml").is_file() {
        let empty = scratch.join("squawk.toml");
        fs::write(&empty, "").map_err(|e| e.to_string())?;
        args.extend(["--config".into(), empty.display().to_string()]);
    }

    if tool == "vacuum" {
        let (present, unsafe_config) = specs::inspect_vacuum_config(root)?;
        if unsafe_config {
            let isolated = scratch.join("vacuum.conf.yaml");
            fs::write(&isolated, "{}\n").map_err(|e| e.to_string())?;
            args.extend(["--config".into(), isolated.display().to_string()]);
            config.clear();
            limitations.push(
                "the project's vacuum configuration loads custom functions or external rulesets, \
                 which could run repository code or make network calls: default rules were used \
                 instead"
                    .into(),
            );
        } else {
            *config = present;
        }
    }

    if tool == "clj-kondo" {
        let empty = scratch.join("clj-kondo-config");
        fs::create_dir_all(&empty).map_err(|e| e.to_string())?;
        args.extend([
            "--config-dir".into(),
            empty.display().to_string(),
            "--lint".into(),
        ]);
        if root.join(".clj-kondo").is_dir() {
            limitations.push(
                "the project's .clj-kondo configuration was not read: its hooks and imported \
                 configs run repository code; default rules were used instead"
                    .into(),
            );
        }
    }

    Ok(())
}

/// SARIF through the CI reader, so locations and limits follow one implementation.
fn sarif(text: &str, tool: &str) -> Result<(Vec<CiDiagnostic>, Vec<String>), String> {
    let id = SourceSnapshotId(sha256(b"lint"));
    let mut facts = CiFacts::new(id, CiFormat::Sarif, tool.into());
    ci::sarif(text, &mut facts).map_err(|e| e.to_string())?;
    Ok((facts.diagnostics, facts.limitations))
}

#[cfg(test)]
mod tests;
