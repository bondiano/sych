//! The pinned linters Sych runs and the files each one reads.

use super::specs;
use crate::git::LocalSnapshot;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Format {
    Sarif,
    /// `actionlint -format '{{json .}}'`.
    ActionlintJson,
    /// `squawk --reporter json`.
    SquawkJson,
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

fn action_or_workflow(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    workflow(path)
        || matches!(name, "action.yml" | "action.yaml")
        || matches!(path, ".github/dependabot.yml" | ".github/dependabot.yaml")
}

pub(super) const LINTERS: [Linter; 10] = [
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
