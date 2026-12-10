//! ast-grep with the project's own rules, taken from the target branch only: its `sgconfig.yml`
//! and the rule and utility directories it names are read from the target tip into a scratch
//! directory, so a change is never checked by rules it edits. Without an `sgconfig.yml` on the
//! target tip ast-grep does not run. Native custom languages are never loaded, and nothing is
//! rewritten.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use sych_core::{RepoPath, SourceSide};

use super::easement::under;
use super::linters::{Format, Linter, ext};
use super::specs;
use crate::git::LocalSnapshot;

pub(super) const TOOL: &str = "ast-grep";
const CONFIG: &str = "sgconfig.yml";

/// The languages ast-grep 0.51 parses by file extension (`.env`, a secret path, is left out).
// shortcut: `languageGlobs` in the target tip's `sgconfig.yml` is not read, so a file it maps to
// a language from another extension is not scanned; read it when a project asks.
const EXTENSIONS: &[&str] = &[
    "bash", "bats", "cgi", "command", "fcgi", "ksh", "sh", "tmux", "tool", "zsh", "c", "h", "cc",
    "hpp", "cpp", "c++", "hh", "cxx", "cu", "ino", "cs", "css", "scss", "dart", "ex", "exs", "go",
    "hs", "hcl", "nomad", "tf", "tfvars", "workflow", "html", "htm", "xhtml", "java", "cjs", "js",
    "mjs", "jsx", "json", "kt", "ktm", "kts", "lua", "markdown", "md", "nix", "php", "py", "py3",
    "pyi", "bzl", "bazel", "rb", "rbw", "gemspec", "rs", "scala", "sc", "sbt", "sol", "swift",
    "tsx", "ts", "cts", "mts", "yaml", "yml", "zig",
];

pub(super) const LINTER: Linter = Linter {
    tool: TOOL,
    selects: |_, p| ext(p, EXTENSIONS),
    // The head's configuration is never read: the target tip's is passed with `--config`.
    configs: &[],
    format: Format::Sarif,
    // `--` and the files, relative to the root so rules' `files` globs match, are added at run time.
    args: &["scan", "--format", "sarif", "--custom-languages", "ignore"],
};

/// Whether the target tip has the configuration ast-grep runs with.
pub(super) fn configured(snapshot: &LocalSnapshot) -> bool {
    target_text(snapshot, CONFIG).is_some()
}

fn target_text(snapshot: &LocalSnapshot, path: &str) -> Option<Arc<str>> {
    let path: RepoPath = path.parse().ok()?;
    snapshot
        .blob(SourceSide::TargetTip, &path)
        .ok()
        .map(|(_, text)| text)
}

/// Writes the target tip's `sgconfig.yml`, and the YAML files under the `ruleDirs` and `utilDirs`
/// it names, under `scratch`, passes it with `--config` and lists them in `config`. A change to
/// any of them is a limitation: what ran is the target branch's, not the change's.
pub(super) fn trusted_config(
    snapshot: &LocalSnapshot,
    scratch: &Path,
    args: &mut Vec<String>,
    config: &mut Vec<String>,
    limitations: &mut Vec<String>,
) -> Result<(), String> {
    let text = target_text(snapshot, CONFIG).ok_or("no sgconfig.yml on the target branch")?;
    let docs = specs::parse_yaml_docs(&text).map_err(|e| format!("{CONFIG}: {e}"))?;
    let dirs = docs
        .iter()
        .flat_map(|doc| ["ruleDirs", "utilDirs"].map(|key| doc.get(key)))
        .flatten()
        .flat_map(|value| match value {
            Value::Array(items) => items.iter().collect(),
            other => vec![other],
        })
        .map(|dir| {
            dir.as_str().and_then(specs::repo_rel).ok_or_else(|| {
                format!("{CONFIG} names {dir}, which is not a directory inside the repository")
            })
        })
        .collect::<Result<Vec<String>, String>>()?;
    let rules: Vec<RepoPath> = snapshot
        .list_paths(SourceSide::TargetTip)
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|p| ext(p.as_str(), &["yml", "yaml"]) && dirs.iter().any(|d| under(p.as_str(), d)))
        .collect();
    let root = scratch.join(TOOL);
    for path in [CONFIG.to_owned()]
        .into_iter()
        .chain(rules.iter().map(|p| p.as_str().to_owned()))
    {
        let text = target_text(snapshot, &path).ok_or_else(|| format!("{path} is not readable"))?;
        let dest = root.join(&path);
        fs::create_dir_all(dest.parent().unwrap_or(&root)).map_err(|e| e.to_string())?;
        fs::write(&dest, text.as_bytes()).map_err(|e| format!("{path}: {e}"))?;
        config.push(path);
    }
    args.extend(["--config".into(), root.join(CONFIG).display().to_string()]);
    // A project review has no change: every rule is the project's own.
    if snapshot.snapshot.is_project() {
        return Ok(());
    }

    let edited: BTreeSet<&str> = snapshot
        .manifest
        .files
        .iter()
        .flat_map(|f| f.new.iter().chain(&f.old))
        .map(|s| s.path.as_str())
        .filter(|p| *p == CONFIG || dirs.iter().any(|d| under(p, d)))
        .collect();
    if !edited.is_empty() {
        limitations.push(format!(
            "this change edits the ast-grep configuration or rules ({}): those edits were \
             ignored, the target branch's ran",
            Vec::from_iter(edited).join(", ")
        ));
    }

    Ok(())
}
