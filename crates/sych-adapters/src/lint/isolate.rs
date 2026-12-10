//! Arguments that keep a linter off project code its configuration would run and off files
//! outside the repository, and that point it at the pinned tools and data it reads, each with the
//! limitation it costs.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{run, specs};
use crate::semantic::Resolve;
use crate::tools::{self, ToolError, host_target};

/// jactionlint's baseline, which its config file enables.
const BASELINE: &str = ".github/jactionlint-baseline.json";

pub(super) fn isolate(
    tool: &str,
    root: &Path,
    scratch: &Path,
    resolve: &Resolve<'_>,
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

    if tool == "jactionlint" {
        // The workspace has no `.git`, so jactionlint finds no project config on its own.
        let found = config.iter().find(|c| *c != BASELINE).cloned();
        if let Some(found) = found {
            if reads_outside(root, &found, &["extends", "baseline"])? {
                config.clear();
                limitations.push(outside_config(tool));
            } else {
                args.extend(["-c".into(), root.join(found).display().to_string()]);
            }
        }

        match pinned(resolve, "shellcheck") {
            Ok(shellcheck) => args.push(format!("--shellcheck={}", shellcheck.display())),
            Err(err) => {
                args.push("--shellcheck=".into());
                limitations.push(format!(
                    "run: scripts were not checked by shellcheck: {err}"
                ));
            }
        }
    }

    if tool == "agnix"
        && config.iter().any(|c| c == ".agnix.toml")
        && reads_outside(root, ".agnix.toml", &["extend"])?
    {
        let empty = scratch.join("agnix.toml");
        fs::write(&empty, "").map_err(|e| e.to_string())?;
        args.extend(["-c".into(), empty.display().to_string()]);
        config.clear();
        limitations.push(outside_config(tool));
    }

    if tool == "kubeconform" {
        let list = pinned(resolve, "kubernetes-schemas")
            .map_err(|err| format!("the pinned Kubernetes schemas: {err}"))?;
        let dir = list
            .parent()
            .ok_or("the pinned Kubernetes schemas: no directory")?;
        // Only this local location: a kind without a pinned schema is reported, never fetched.
        args.extend([
            "-schema-location".into(),
            format!(
                "{}/{{{{ .ResourceKind }}}}{{{{ .KindSuffix }}}}.json",
                dir.display()
            ),
        ]);
    }

    Ok(())
}

fn pinned(resolve: &Resolve<'_>, name: &str) -> Result<PathBuf, ToolError> {
    resolve(tools::sole_pinned(name)?, &host_target())
}

fn outside_config(tool: &str) -> String {
    format!(
        "the project's {tool} configuration reads files outside the repository, whose text an \
         error could echo: default rules were used instead"
    )
}

/// Whether the project config at `path` names, under one of `keys`, a file outside the
/// repository; a config that does not parse fails the run as the linter itself would.
fn reads_outside(root: &Path, path: &str, keys: &[&str]) -> Result<bool, String> {
    let text = fs::read_to_string(root.join(path)).map_err(|e| format!("{path}: {e}"))?;
    let docs = specs::parse_structured_docs(path, &text)
        .ok_or_else(|| format!("{path}: unknown format"))?
        .map_err(|e| format!("{path}: {e}"))?;
    let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
    Ok(docs.iter().any(|doc| {
        keys.iter()
            .filter_map(|k| doc.get(*k))
            .flat_map(named)
            .any(|p| specs::repo_rel_from(dir, p).is_none())
    }))
}

fn named(value: &Value) -> Vec<&str> {
    match value {
        // `baseline: auto` (or a boolean) is the default file inside the repository.
        Value::String(s) if s != "auto" => vec![s.as_str()],
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jactionlint(config: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
        let root = tempfile::tempdir().expect("root");
        fs::create_dir_all(root.path().join(".github")).expect("mkdir");
        fs::write(root.path().join(".github/jactionlint.yaml"), config).expect("write");
        let resolve = |_: &'static tools::PinnedTool, _: &str| Ok(PathBuf::from("/pinned/sc"));
        let (mut args, mut found, mut limitations) = (Vec::new(), Vec::new(), Vec::new());
        found.push(".github/jactionlint.yaml".to_owned());
        isolate(
            "jactionlint",
            root.path(),
            root.path(),
            &resolve,
            &mut args,
            &mut found,
            &mut limitations,
        )
        .expect("isolated");
        let root = root.path().display().to_string();
        let args = args.iter().map(|a| a.replace(&root, "<root>")).collect();
        (args, found, limitations)
    }

    #[test]
    fn a_config_that_reads_outside_the_repository_is_not_used() {
        let (args, found, limitations) = jactionlint("extends: [shared.yaml]\nbaseline: auto\n");
        assert_eq!(
            args,
            [
                "-c",
                "<root>/.github/jactionlint.yaml",
                "--shellcheck=/pinned/sc"
            ]
        );
        assert_eq!(found.len(), 1);
        assert!(limitations.is_empty(), "{limitations:?}");

        for config in ["extends: [/etc/passwd]\n", "baseline: ../../secret.json\n"] {
            let (args, found, limitations) = jactionlint(config);
            assert_eq!(args, ["--shellcheck=/pinned/sc"], "{config}");
            assert_eq!(found, [] as [String; 0]);
            assert!(
                limitations[0].contains("outside the repository"),
                "{limitations:?}"
            );
        }

        let root = tempfile::tempdir().expect("root");
        for (config, outside) in [
            ("extend = [\"base.toml\"]\n", false),
            ("extend = [\"~/x\"]\n", true),
        ] {
            fs::write(root.path().join(".agnix.toml"), config).expect("write");
            assert_eq!(
                reads_outside(root.path(), ".agnix.toml", &["extend"]),
                Ok(outside)
            );
        }
    }
}
