//! The pinned linters Sych runs and the files each one reads.

use std::sync::Arc;

use sych_core::{RepoPath, SourceSide};

use super::specs;
use crate::git::LocalSnapshot;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Format {
    Sarif,
    /// `squawk --reporter json`.
    SquawkJson,
    /// `shellcheck --format=json1`.
    ShellcheckJson,
    /// `kubeconform -output json -verbose`.
    KubeconformJson,
}

pub(super) struct Linter {
    pub(super) tool: &'static str,
    pub(super) selects: fn(&LocalSnapshot, &str) -> bool,
    /// Project files the linter reads its configuration from.
    pub(super) configs: &'static [&'static str],
    pub(super) format: Format,
    pub(super) args: &'static [&'static str],
}

pub(super) fn ext(path: &str, wanted: &[&str]) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, e)| wanted.contains(&e))
}

fn workflow(path: &str) -> bool {
    path.starts_with(".github/workflows/") && ext(path, &["yml", "yaml"])
}

fn name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The head text of `path`, when it is readable.
fn head_text(snapshot: &LocalSnapshot, path: &str) -> Option<Arc<str>> {
    let path: RepoPath = path.parse().ok()?;
    snapshot
        .blob(SourceSide::Head, &path)
        .ok()
        .map(|(_, text)| text)
}

pub(crate) fn dockerfile(path: &str) -> bool {
    let name = name(path);
    let named = matches!(name, "Dockerfile" | "Containerfile") || name.starts_with("Dockerfile.");
    // `Dockerfile.dockerignore` is the ignore file of that Dockerfile.
    (named || ext(path, &["dockerfile", "Dockerfile"])) && !name.ends_with(".dockerignore")
}

/// `*.sh` and `*.bash`, and files without an extension whose shebang names sh, bash, dash or ksh.
pub(crate) fn shell_script(snapshot: &LocalSnapshot, path: &str) -> bool {
    if ext(path, &["sh", "bash"]) {
        return true;
    }

    !name(path).contains('.')
        && head_text(snapshot, path).is_some_and(|text| {
            let shebang = text.lines().next().and_then(|l| l.strip_prefix("#!"));
            let mut words = shebang.into_iter().flat_map(str::split_whitespace);
            let program = words.next().map(name);
            let program = if program == Some("env") {
                words.find(|w| !w.starts_with('-'))
            } else {
                program
            };
            matches!(program, Some("sh" | "bash" | "dash" | "ksh"))
        })
}

/// YAML with a top-level `apiVersion:` and `kind:` and no `{{`: a Helm or other template cannot
/// be validated before it is rendered.
fn kubernetes_manifest(snapshot: &LocalSnapshot, path: &str) -> bool {
    ext(path, &["yaml", "yml"])
        && head_text(snapshot, path).is_some_and(|text| {
            let top = |key: &str| text.lines().any(|l| l.starts_with(key));
            top("apiVersion:") && top("kind:") && !text.contains("{{")
        })
}

/// Coding-agent instructions, skills, plugins, hooks and MCP configurations agnix validates.
fn agent_config(path: &str) -> bool {
    let (dirs, name) = path.rsplit_once('/').unwrap_or(("", path));
    matches!(
        name,
        "AGENTS.md"
            | "AGENTS.override.md"
            | "CLAUDE.md"
            | "CLAUDE.local.md"
            | "GEMINI.md"
            | "SKILL.md"
            | ".mcp.json"
            | ".cursorrules"
            | ".windsurfrules"
    ) || path == ".github/copilot-instructions.md"
        || dirs.split('/').any(|d| {
            matches!(
                d,
                ".claude" | ".claude-plugin" | ".cursor" | ".codex" | ".gemini" | ".clinerules"
            )
        })
        || [".github/instructions", ".github/agents", ".github/prompts"]
            .iter()
            .any(|d| {
                dirs.strip_prefix(d)
                    .is_some_and(|r| r.is_empty() || r.starts_with('/'))
            })
}

fn action_or_workflow(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    workflow(path)
        || matches!(name, "action.yml" | "action.yaml")
        || matches!(path, ".github/dependabot.yml" | ".github/dependabot.yaml")
}

pub(super) const LINTERS: [Linter; 14] = [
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
        tool: "hadolint",
        selects: |_, p| dockerfile(p),
        configs: &[".hadolint.yaml", ".hadolint.yml"],
        format: Format::Sarif,
        args: &["--no-color", "--no-fail", "--format", "sarif"],
    },
    Linter {
        tool: "shellcheck",
        selects: shell_script,
        configs: &[".shellcheckrc", "shellcheckrc"],
        format: Format::ShellcheckJson,
        args: &["--format=json1"],
    },
    Linter {
        tool: "kubeconform",
        selects: kubernetes_manifest,
        configs: &[],
        format: Format::KubeconformJson,
        // `-schema-location` (the pinned schemas, nothing remote) is added at run time.
        args: &["-strict", "-output", "json", "-verbose"],
    },
    Linter {
        tool: "agnix",
        selects: |_, p| agent_config(p),
        configs: &[".agnix.toml"],
        format: Format::Sarif,
        args: &["--format", "sarif"],
    },
    Linter {
        tool: "arbitre",
        selects: |_, p| action_or_workflow(p),
        // In the order it reads them; the first present is passed with `-c` at run time.
        configs: &[
            ".github/arbitre.yaml",
            ".github/arbitre.yml",
            ".github/jactionlint.yaml",
            ".github/jactionlint.yml",
            ".github/actionlint.yaml",
            ".github/actionlint.yml",
            ".github/arbitre-baseline.json",
        ],
        format: Format::Sarif,
        // The correctness profile is what actionlint checks; zizmor covers the security posture.
        // `--shellcheck=` names the pinned shellcheck at run time; pyflakes is never run.
        args: &[
            "--no-online",
            "--no-color",
            "--profile",
            "correctness",
            "--pyflakes=",
            "--format",
            "sarif",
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
