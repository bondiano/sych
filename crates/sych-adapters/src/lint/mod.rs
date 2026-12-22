//! Pinned linters on the head's changed files: ruff for Python, oxlint for JS/TS (also where no
//! TypeScript backend applies), sqruff for SQL, squawk for PostgreSQL migrations, vacuum for
//! `OpenAPI` and `AsyncAPI` 3 specifications, mago for PHP, jarl for R, clj-kondo for Clojure,
//! hadolint for Dockerfiles, shellcheck for shell scripts, kubeconform for Kubernetes manifests
//! (against pinned schemas), agnix for coding-agent configuration, arbitre and zizmor for
//! GitHub workflows, actions and Dependabot, and ast-grep with the target branch's own rules (see
//! [`astgrep`]). Each is a single verified binary that reads source and its own config but never
//! executes repository code: it runs on a materialized head with an empty `PATH` and `HOME`, no
//! network options, and a time bound. `oasdiff` checks `DIFF_BASE` vs `HEAD` `OpenAPI`
//! specifications for breaking changes (see [`oasdiff`]), and `easement` checks the architecture
//! of each project an `easement.yml` roots (see [`easement`]).

mod astgrep;
mod attached;
pub(crate) mod easement;
pub mod inventory;
mod isolate;
mod kubeconform;
mod linters;
mod oasdiff;
pub(crate) mod run;
mod specs;

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use serde_json::json;
use sych_core::{
    BackendStatus, ChangeStatus, CiDiagnostic, CiFacts, CiFormat, LintFacts, Producer,
    SchemaVersion, SourceSide, SourceSnapshotId, canonical_sha256, sha256,
};

pub(crate) use attached::analyze_attached_infra;

use crate::ci;
use crate::git::{LocalSnapshot, SnapshotError};
use crate::sandbox::{self, NOT_ISOLATED};
use crate::semantic::{Options, Resolve};
use crate::tools::{self, ToolError, host_target};
use linters::{Format, LINTERS, Linter};

pub(crate) const MAX_WORKSPACE_BLOB_BYTES: u64 = 4 << 20;
/// Files one linter run reads at most.
const MAX_BATCH_FILES: usize = 200;

/// One document per linter with changed files it reads, and one per easement project the diff
/// touches; tool failures are reported inside.
#[tracing::instrument(level = "info", name = "lint", skip_all)]
pub fn collect(snapshot: &LocalSnapshot, options: &Options<'_>) -> Vec<LintFacts> {
    let resolve = options.resolve;
    let wanted = wanted(snapshot);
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

                    let _ = run_linter(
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
    drop_workflow_overlaps(&mut out);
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

/// Each linter with the changed head files it reads; ast-grep only when the target tip
/// configures it.
fn wanted(snapshot: &LocalSnapshot) -> Vec<(&'static Linter, Vec<&str>)> {
    let changed: Vec<&str> = snapshot
        .manifest
        .files
        .iter()
        .filter(|f| f.status != ChangeStatus::Deleted)
        .filter_map(|f| f.new.as_ref())
        .map(|s| s.path.as_str())
        .collect();
    LINTERS
        .iter()
        .chain([&astgrep::LINTER])
        .map(|l| {
            let files: Vec<&str> = changed
                .iter()
                .copied()
                .filter(|p| (l.selects)(snapshot, p))
                .collect();
            (l, files)
        })
        .filter(|(l, files)| {
            !files.is_empty() && (l.tool != astgrep::TOOL || astgrep::configured(snapshot))
        })
        .collect()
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
) -> u32 {
    if files.is_empty() {
        return 0;
    }

    let binary = match tools::sole_pinned(linter.tool).and_then(|t| resolve(t, &host_target())) {
        Ok(binary) => binary,
        Err(err) => {
            facts.status = match err {
                ToolError::Unsupported(_) => BackendStatus::Unsupported,
                _ => BackendStatus::Failed,
            };
            facts.limitations.push(err.to_string());
            return 0;
        }
    };
    facts.config = linter
        .configs
        .iter()
        .filter(|c| root.join(c).is_file())
        .map(|c| (*c).to_owned())
        .collect();
    let tracked = specs::tracked_configs_for(linter.tool, linter.configs, snapshot);
    // A project review has no change: every configuration is the project's own.
    let project = snapshot.snapshot.is_project();
    if !project {
        facts.limitations.extend(changed_config(snapshot, &tracked));
    }

    let mut args: Vec<String> = linter.args.iter().map(|a| (*a).to_owned()).collect();
    if let Err(err) = isolate::isolate(
        linter.tool,
        root,
        scratch,
        resolve,
        &mut args,
        &mut facts.config,
        &mut facts.limitations,
    ) {
        facts.status = BackendStatus::Failed;
        facts.limitations.push(format!("{}: {err}", linter.tool));
        return 0;
    }

    if linter.tool == astgrep::TOOL
        && let Err(err) = astgrep::trusted_config(
            snapshot,
            scratch,
            &mut args,
            &mut facts.config,
            &mut facts.limitations,
        )
    {
        facts.status = BackendStatus::Failed;
        facts.limitations.push(format!("{}: {err}", linter.tool));
        return 0;
    }

    if linter.tool == "vacuum" && !facts.config.is_empty() && !project {
        let extra: Vec<&str> = facts
            .config
            .iter()
            .map(String::as_str)
            .filter(|c| !tracked.contains(c))
            .collect();
        facts.limitations.extend(changed_config(snapshot, &extra));
    }

    if !sandbox::isolated() {
        facts.limitations.push(NOT_ISOLATED.into());
    }

    // One run per batch keeps a whole project under the argument limit and the time bound.
    let mut validated = 0_u32;
    for batch in files.chunks(MAX_BATCH_FILES) {
        let mut args = args.clone();
        append_file_args(linter.tool, root, batch, &mut args);
        validated = validated.saturating_add(run_batch(
            snapshot, linter, &binary, &args, root, scratch, facts,
        ));
    }
    validated
}

/// One run of `linter` over the files `args` names; a failed run fails the document and says
/// which files it left unchecked, keeping what other batches found.
fn run_batch(
    snapshot: &LocalSnapshot,
    linter: &Linter,
    binary: &Path,
    args: &[String],
    root: &Path,
    scratch: &Path,
    facts: &mut LintFacts,
) -> u32 {
    let out = match run::run(binary, args, root, scratch, &[], run::TIMEOUT) {
        Ok(out) => out,
        Err(err) => {
            facts.status = BackendStatus::Failed;
            facts.limitations.push(format!("{}: {err}", linter.tool));
            return 0;
        }
    };
    // Absolute locations become repository paths before parsing.
    let root_text = root.display().to_string();
    let stdout = String::from_utf8_lossy(&out.stdout)
        .replace(&format!("file://{root_text}/"), "")
        .replace(&format!("{root_text}/"), "");
    let mut validated = 0_u32;
    let parsed = if linter.tool == "vacuum" && !out.status.success() {
        Err(format!("exit status {}", out.status))
    } else {
        match linter.format {
            Format::Sarif => sarif(&stdout, linter.tool),
            Format::SquawkJson => run::squawk(&stdout, out.status.code()),
            Format::ShellcheckJson => run::shellcheck(&stdout, out.status.code()),
            Format::KubeconformJson => kubeconform::parse(&stdout, root).map(|parsed| {
                validated = u32::try_from(parsed.validated).unwrap_or(u32::MAX);
                // shortcut: a batch that validated nothing marks the whole run unchecked; per-batch
                // status would need per-file statuses in `LintFacts`.
                if parsed.validated == 0 && !parsed.unchecked.is_empty() {
                    facts.status = BackendStatus::Unsupported;
                }

                (parsed.diagnostics, parsed.unchecked)
            }),
        }
    };
    match parsed {
        Ok((diagnostics, limitations)) => {
            facts.limitations.extend(limitations);
            facts
                .diagnostics
                .extend(diagnostics.into_iter().map(|mut d| {
                    d.code_ref =
                        d.path.parse().ok().and_then(|p| {
                            snapshot.code_ref(SourceSide::Head, &p, d.line, d.line).ok()
                        });
                    d
                }));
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
    validated
}

pub(crate) fn is_dockerfile(path: &str) -> bool {
    linters::dockerfile(path)
}

pub(crate) fn is_shell_script(snapshot: &LocalSnapshot, path: &str) -> bool {
    linters::shell_script(snapshot, path)
}

/// arbitre's correctness profile shares rules such as `template-injection` with zizmor: one
/// report per file, line and rule, zizmor's, as long as zizmor's report is usable.
fn drop_workflow_overlaps(out: &mut [LintFacts]) {
    let zizmor: HashSet<(String, u32, String)> = out
        .iter()
        .filter(|f| f.producer.name == "zizmor" && f.status == BackendStatus::Ready)
        .flat_map(|f| &f.diagnostics)
        .filter_map(|d| {
            let rule = d.code.as_deref()?;
            let rule = rule.strip_prefix("zizmor/").unwrap_or(rule);
            Some((d.path.clone(), d.line, rule.to_owned()))
        })
        .collect();
    for facts in out.iter_mut().filter(|f| f.producer.name == "arbitre") {
        facts.diagnostics.retain(|d| {
            d.code
                .as_ref()
                .is_none_or(|rule| !zizmor.contains(&(d.path.clone(), d.line, rule.clone())))
        });
    }
}

fn append_file_args(tool: &str, root: &Path, files: &[&str], args: &mut Vec<String>) {
    if tool == "squawk" {
        // `squawk` expands positional patterns via `glob::glob` in `root` and matches them
        // against `.squawk.toml`'s repository-relative `excluded_paths`; `--` prevents option
        // injection and `specs::escape_glob` keeps metacharacters literal.
        args.push("--".into());
        args.extend(files.iter().map(|f| specs::escape_glob(f)));
    } else if tool == astgrep::TOOL {
        // Relative to the root, as from the project root, so that rules' `files` globs match.
        args.push("--".into());
        args.extend(files.iter().map(|f| format!("./{f}")));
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

/// SARIF through the CI reader, so locations and limits follow one implementation.
fn sarif(text: &str, tool: &str) -> Result<(Vec<CiDiagnostic>, Vec<String>), String> {
    let id = SourceSnapshotId(sha256(b"lint"));
    let mut facts = CiFacts::new(id, CiFormat::Sarif, tool.into());
    ci::sarif(text, &mut facts).map_err(|e| e.to_string())?;
    Ok((facts.diagnostics, facts.limitations))
}

#[cfg(test)]
mod tests;
