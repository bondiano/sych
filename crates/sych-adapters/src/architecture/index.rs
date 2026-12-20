//! A pinned SCIP indexer on one project of a materialized side, in the environment easement's
//! indexers get: a `PATH` of the pinned indexers alone, an empty `HOME`, no network where bwrap
//! can make a namespace, cargo unable to compile (so no build script or proc-macro runs),
//! scip-python given an empty environment (so no `python` or `pip` runs) and no package script.
//! A run past its time or memory bound is killed, and an index past its size bound is not read
//! (`tooling.indexers`).

use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use sych_core::{BackendStatus, Language};

use crate::git::Materialized;
use crate::lint::easement::{self, Failure, under};
use crate::lint::run;
use crate::semantic::{Options, tsproject};

/// Maximum retries after stripping missing `tsconfig*.json` `extends` targets reported via
/// `TS6053`: handles direct and one-level chained configs without unbounded looping.
const MAX_TSCONFIG_RETRIES: usize = 2;

/// Tail lines kept from an indexer's stderr (or stdout when stderr is empty) on failure.
const FAILURE_TAIL_LINES: usize = 5;

/// The SCIP index of the `language` project in `dir` of the workspace at `root`; what the run
/// costs goes to `limitations`.
pub(super) fn index(
    language: Language,
    root: &Path,
    m: &Materialized,
    dir: &str,
    scratch: &Path,
    options: &Options<'_>,
    limitations: &mut Vec<String>,
) -> Result<Vec<u8>, Failure> {
    fs::create_dir_all(scratch).map_err(|e| failed(format!("scratch directory: {e}")))?;
    let languages = BTreeSet::from([language]);
    let vars = easement::environment(root, m, dir, &languages, scratch, options, limitations)?;
    let bin = scratch.join("bin");
    let output = scratch.join("index.scip");
    let project = root.join(dir);
    let out = output.display().to_string();
    let (program, args): (&str, Vec<String>) = match language {
        Language::Rust => (
            "rust-analyzer",
            vec!["scip".into(), ".".into(), "--output".into(), out],
        ),
        Language::Go => ("scip-go", vec![format!("--output={out}")]),
        Language::Typescript => {
            let mut args = vec!["index".into(), "--output".into(), out];
            if !project.join("tsconfig.json").is_file() {
                args.push("--infer-tsconfig".into());
            }

            ("scip-typescript", args)
        }
        Language::Python => (
            "scip-python",
            vec![
                "index".into(),
                ".".into(),
                "--project-name".into(),
                python_project(&project, dir),
                "--project-version".into(),
                "0".into(),
                "--output".into(),
                out,
            ],
        ),
    };
    let (timeout, memory) = easement::bounds(&options.tooling.indexers);
    let mut restored = RestoreFiles::default();
    let mut skipped_extends = BTreeSet::new();
    let mut attempt = 0;
    let ran = loop {
        let ran = run::run_within(
            &bin.join(program),
            &args,
            &project,
            scratch,
            &vars,
            timeout,
            memory,
        )
        .map_err(|e| failed(format!("{program}: {e}")))?;
        if ran.status.success()
            || language != Language::Typescript
            || attempt >= MAX_TSCONFIG_RETRIES
        {
            break ran;
        }

        let missing = missing_tsconfig_files(&ran.stderr, &ran.stdout);
        let stripped = strip_project_extends(root, m, dir, &missing, &mut restored);
        if stripped.is_empty() {
            break ran;
        }

        skipped_extends.extend(stripped);
        let _ = fs::remove_file(&output);
        attempt += 1;
    };
    drop(restored);
    if !ran.status.success() {
        let detail = failure_output(&ran.stderr, &ran.stdout);
        return Err(failed(format!("{program} {}: {detail}", ran.status)));
    }

    if !skipped_extends.is_empty() {
        let listed: Vec<&str> = skipped_extends.iter().map(String::as_str).collect();
        limitations.push(format!(
            "tsconfig extends not installed (skipped {}): compiler options inherited from \
             them were not applied",
            listed.join(", ")
        ));
    }

    let size = fs::metadata(&output)
        .map_err(|e| failed(format!("{program} wrote no index: {e}")))?
        .len();
    let most = u64::from(options.tooling.indexers.max_index_mb) << 20;
    if size > most {
        return Err(failed(format!(
            "{program} wrote an index of {size} bytes, past the {most} it may have"
        )));
    }

    fs::read(&output).map_err(|e| failed(format!("{program} index: {e}")))
}

/// Restores materialized files rewritten for a retry so the shared workspace stays unchanged.
#[derive(Default)]
struct RestoreFiles(Vec<(PathBuf, Vec<u8>)>);

impl RestoreFiles {
    fn record(&mut self, path: PathBuf, original: Vec<u8>) {
        if !self.0.iter().any(|(recorded, _)| recorded == &path) {
            self.0.push((path, original));
        }
    }
}

impl Drop for RestoreFiles {
    fn drop(&mut self) {
        for (path, original) in self.0.drain(..) {
            let _ = fs::write(&path, &original);
        }
    }
}

/// The last non-empty lines of `stderr`, falling back to `stdout` when `stderr` is empty
/// (`scip-typescript` writes diagnostics and errors to stdout).
fn failure_output(stderr: &[u8], stdout: &[u8]) -> String {
    let tail = |bytes: &[u8]| -> Vec<String> {
        let mut lines: Vec<String> = String::from_utf8_lossy(bytes)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .rev()
            .take(FAILURE_TAIL_LINES)
            .map(str::to_owned)
            .collect();
        lines.reverse();
        lines
    };
    let lines = tail(stderr);
    let lines = if lines.is_empty() {
        tail(stdout)
    } else {
        lines
    };
    lines.join(" | ")
}

/// Specifiers named in TypeScript `error TS6053: File '<spec>' not found.` diagnostics.
fn missing_tsconfig_files(stderr: &[u8], stdout: &[u8]) -> BTreeSet<String> {
    const PREFIX: &str = "error TS6053: File '";
    const SUFFIX: &str = "' not found.";
    let mut missing = BTreeSet::new();
    for bytes in [stderr, stdout] {
        for line in String::from_utf8_lossy(bytes).lines() {
            if let Some((_, rest)) = line.split_once(PREFIX)
                && let Some((spec, _)) = rest.split_once(SUFFIX)
                && !spec.is_empty()
            {
                missing.insert(spec.to_owned());
            }
        }
    }
    missing
}

/// Strips `missing` `extends` entries from materialized `tsconfig*.json` files belonging to `dir`
/// (or its ancestor directories up to `root`), recording originals in `restored`.
fn strip_project_extends(
    root: &Path,
    m: &Materialized,
    dir: &str,
    missing: &BTreeSet<String>,
    restored: &mut RestoreFiles,
) -> Vec<String> {
    if missing.is_empty() {
        return Vec::new();
    }

    let mut stripped = Vec::new();
    for path in m.blobs.keys() {
        let rel = path.as_str();
        let (parent, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        if !tsproject::is_tsconfig(name) || !(under(rel, dir) || is_ancestor_dir(parent, dir)) {
            continue;
        }

        let full = root.join(rel);
        let Ok(original) = fs::read(&full) else {
            continue;
        };
        let Ok(text) = String::from_utf8(original.clone()) else {
            continue;
        };
        let Some((rewritten, removed)) = strip_missing_extends(&text, missing) else {
            continue;
        };
        restored.record(full.clone(), original);
        if fs::write(&full, rewritten).is_ok() {
            stripped.extend(removed);
        }
    }
    stripped
}

fn is_ancestor_dir(ancestor: &str, dir: &str) -> bool {
    if ancestor.is_empty() {
        return true;
    }

    dir.strip_prefix(ancestor)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn matches_missing(spec: &str, missing: &BTreeSet<String>) -> bool {
    missing.contains(spec)
        || missing.contains(&format!("{spec}.json"))
        || missing.contains(&format!("{spec}/tsconfig.json"))
}

/// Removes `extends` entries matching `missing` from a JSONC tsconfig, returning the rewritten
/// JSON and removed specifiers when the file changed.
fn strip_missing_extends(text: &str, missing: &BTreeSet<String>) -> Option<(String, Vec<String>)> {
    let mut tsconfig: Value = serde_json::from_str(&tsproject::strip_jsonc(text)).ok()?;
    let obj = tsconfig.as_object_mut()?;
    let mut removed = Vec::new();
    let drop_key = match obj.get_mut("extends")? {
        Value::String(spec) => {
            if matches_missing(spec, missing) {
                removed.push(spec.clone());
                true
            } else {
                false
            }
        }
        Value::Array(items) => {
            items.retain(|item| match item.as_str() {
                Some(spec) if matches_missing(spec, missing) => {
                    removed.push(spec.to_owned());
                    false
                }
                _ => true,
            });
            items.is_empty()
        }
        _ => false,
    };
    if removed.is_empty() {
        return None;
    }

    if drop_key {
        obj.remove("extends");
    }

    let rewritten = serde_json::to_string_pretty(&tsconfig).ok()?;
    Some((rewritten, removed))
}

/// The name scip-python gives the project's package: `[project] name` of its
/// `pyproject.toml`, else its directory's, else `root`.
fn python_project(project: &Path, dir: &str) -> String {
    fs::read_to_string(project.join("pyproject.toml"))
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok())
        .and_then(|t| t.get("project")?.get("name")?.as_str().map(str::to_owned))
        .or_else(|| {
            dir.rsplit('/')
                .next()
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "root".to_owned())
}

fn failed(why: String) -> Failure {
    (BackendStatus::Failed, why)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_output_falls_back_to_stdout_when_stderr_is_empty() {
        assert_eq!(
            failure_output(
                b"",
                b"line 1\n\nerror TS6053: File 'x' not found.\nerror: no files\n"
            ),
            "line 1 | error TS6053: File 'x' not found. | error: no files"
        );
        assert_eq!(
            failure_output(b"stderr wins\n", b"stdout ignored\n"),
            "stderr wins"
        );
        assert_eq!(
            failure_output(b"", b"1\n2\n3\n4\n5\n6\n7\n"),
            "3 | 4 | 5 | 6 | 7"
        );
    }

    #[test]
    fn extracts_ts6053_missing_files_with_or_without_source_prefix() {
        let out = b"\
error TS6053: File '@tsconfig/node24/tsconfig.json' not found.\n\
tsconfig.app.json(2,14): error TS6053: File '@vue/tsconfig/tsconfig.dom.json' not found.\n\
error TS6053: File 'astro/tsconfigs/strict' not found.\n\
unrelated line\n";
        let missing = missing_tsconfig_files(b"", out);
        let expected: BTreeSet<String> = [
            "@tsconfig/node24/tsconfig.json",
            "@vue/tsconfig/tsconfig.dom.json",
            "astro/tsconfigs/strict",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(missing, expected);
    }

    #[test]
    fn strips_missing_extends_from_jsonc_string_and_array_while_preserving_other_options() {
        let missing: BTreeSet<String> =
            ["@vue/tsconfig/tsconfig.dom.json", "astro/tsconfigs/strict"]
                .into_iter()
                .map(str::to_owned)
                .collect();

        let single = "{\n  // comment\n  \"extends\": \"@vue/tsconfig/tsconfig.dom.json\",\n  \"compilerOptions\": { \"paths\": { \"@/*\": [\"./src/*\"] }, },\n}\n";
        let (rewritten, removed) = strip_missing_extends(single, &missing).expect("rewritten");
        assert_eq!(removed, ["@vue/tsconfig/tsconfig.dom.json"]);
        let parsed: Value = serde_json::from_str(&rewritten).expect("valid json");
        assert!(parsed.get("extends").is_none());
        assert_eq!(
            parsed["compilerOptions"]["paths"]["@/*"],
            serde_json::json!(["./src/*"])
        );

        let array = r#"{"extends": ["./tsconfig.local.json", "astro/tsconfigs/strict"]}"#;
        let (rewritten, removed) = strip_missing_extends(array, &missing).expect("rewritten");
        assert_eq!(removed, ["astro/tsconfigs/strict"]);
        let parsed: Value = serde_json::from_str(&rewritten).expect("valid json");
        assert_eq!(
            parsed["extends"],
            serde_json::json!(["./tsconfig.local.json"])
        );

        let untouched = r#"{"extends": "./tsconfig.app.json"}"#;
        assert!(strip_missing_extends(untouched, &missing).is_none());
    }

    #[test]
    fn restore_files_reverts_original_bytes_on_drop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tsconfig.json");
        fs::write(&path, b"original").expect("write");
        {
            let mut guard = RestoreFiles::default();
            guard.record(path.clone(), b"original".to_vec());
            guard.record(path.clone(), b"intermediate".to_vec());
            fs::write(&path, b"modified").expect("overwrite");
            assert_eq!(fs::read(&path).expect("read"), b"modified");
        }
        assert_eq!(fs::read(&path).expect("restored"), b"original");
    }
}
