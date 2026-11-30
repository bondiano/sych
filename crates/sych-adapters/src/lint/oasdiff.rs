//! `oasdiff breaking` between materialized `DIFF_BASE` and `HEAD` `OpenAPI` specifications,
//! handling file renames and anchoring newly introduced breaking changes on `HEAD`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::json;
use sych_core::{
    BackendStatus, ChangeStatus, CiDiagnostic, LintFacts, Producer, RepoPath, SchemaVersion,
    SourceSide, canonical_sha256,
};

use super::easement::{Workspace, on_changed_line};
use super::{MAX_WORKSPACE_BLOB_BYTES, changed_config, run, specs};
use crate::git::LocalSnapshot;
use crate::sandbox::{self, NOT_ISOLATED};
use crate::semantic::Resolve;
use crate::tools::{self, ToolError, host_target};

const TOOL: &str = "oasdiff";
/// Configuration filenames Go Viper discovers for `oasdiff` (`internal/viper.go` checks both
/// `.oasdiff.*` and legacy dot-less `oasdiff.*` across all Viper config extensions).
const CONFIGS: [&str; 24] = [
    ".oasdiff.yaml",
    ".oasdiff.yml",
    ".oasdiff.json",
    ".oasdiff.toml",
    ".oasdiff.ini",
    ".oasdiff.properties",
    ".oasdiff.props",
    ".oasdiff.prop",
    ".oasdiff.hcl",
    ".oasdiff.tfvars",
    ".oasdiff.dotenv",
    ".oasdiff.env",
    "oasdiff.yaml",
    "oasdiff.yml",
    "oasdiff.json",
    "oasdiff.toml",
    "oasdiff.ini",
    "oasdiff.properties",
    "oasdiff.props",
    "oasdiff.prop",
    "oasdiff.hcl",
    "oasdiff.tfvars",
    "oasdiff.dotenv",
    "oasdiff.env",
];
const ARGS: [&str; 7] = [
    "breaking",
    "--allow-external-refs=false",
    "--open=false",
    "--fetch=false",
    "--composed=false",
    "--format",
    "json",
];

#[derive(Deserialize)]
struct OasdiffChange {
    #[serde(default)]
    id: String,
    #[serde(default)]
    text: String,
    level: u8,
    #[serde(default)]
    operation: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    section: String,
    #[serde(rename = "revisionSource")]
    revision_source: Option<OasdiffSource>,
}

#[derive(Deserialize)]
struct OasdiffSource {
    line: Option<u32>,
}

const PATH_KEYS: [&str; 4] = ["err-ignore", "warn-ignore", "severity-levels", "template"];

/// `OpenAPI` `(diff_base_path, head_path)` pairs modified, renamed, or copied in `snapshot`.
/// Newly added `OpenAPI` specs (`old == None`) and deleted specs (`new == None`) are skipped.
pub(super) fn pairs(snapshot: &LocalSnapshot) -> Vec<(RepoPath, RepoPath)> {
    snapshot
        .manifest
        .files
        .iter()
        .filter(|f| f.status != ChangeStatus::Deleted)
        .filter_map(|f| Some((f.old.as_ref()?, f.new.as_ref()?)))
        .filter(|(old, new)| specs::is_openapi_pair(snapshot, &old.path, &new.path))
        .map(|(old, new)| (old.path.clone(), new.path.clone()))
        .collect()
}

/// Runs `oasdiff breaking` on each `(DIFF_BASE, HEAD)` `OpenAPI` pair and returns one `LintFacts`
/// document when `pairs` is non-empty.
pub(super) fn collect(
    snapshot: &LocalSnapshot,
    pairs: &[(RepoPath, RepoPath)],
    head: &Workspace,
    scratch: &Path,
    resolve: &Resolve<'_>,
) -> Option<LintFacts> {
    if pairs.is_empty() {
        return None;
    }

    let files: Vec<String> = pairs
        .iter()
        .map(|(_, new)| new.as_str().to_owned())
        .collect();
    let mut facts = new_facts(snapshot, files);
    let (root, m) = match head {
        Ok((root, m)) => (root, m),
        Err(err) => {
            return Some(failed(
                facts,
                BackendStatus::Failed,
                format!("workspace: {err}"),
            ));
        }
    };

    let isolated_config = match configure(snapshot, root, scratch, &mut facts) {
        Ok(cfg) => cfg,
        Err(why) => return Some(failed(facts, BackendStatus::Failed, why)),
    };

    if m.over_budget > 0 {
        facts.limitations.push(format!(
            "workspace budget spent: {} files not materialized",
            m.over_budget
        ));
    }

    let binary = match tools::sole_pinned(TOOL).and_then(|t| resolve(t, &host_target())) {
        Ok(binary) => binary,
        Err(err) => {
            let status = match err {
                ToolError::Unsupported(_) => BackendStatus::Unsupported,
                _ => BackendStatus::Failed,
            };
            return Some(failed(facts, status, err.to_string()));
        }
    };

    if !sandbox::isolated() {
        facts.limitations.push(NOT_ISOLATED.into());
    }

    let ctx = PairContext {
        snapshot,
        binary: &binary,
        root,
        scratch,
        isolated_config: isolated_config.as_deref(),
    };
    for (i, (old_path, new_path)) in pairs.iter().enumerate() {
        if let Err(why) = check_pair(&ctx, i, (old_path, new_path), &mut facts) {
            return Some(failed(facts, BackendStatus::Failed, why));
        }
    }

    tracing::info!(
        linter = TOOL,
        status = ?facts.status,
        diagnostics = facts.diagnostics.len(),
        introduced = facts.introduced.len(),
        "oasdiff facts collected"
    );
    Some(facts)
}

struct PairContext<'a> {
    snapshot: &'a LocalSnapshot,
    binary: &'a Path,
    root: &'a Path,
    scratch: &'a Path,
    isolated_config: Option<&'a Path>,
}

fn configure(
    snapshot: &LocalSnapshot,
    root: &Path,
    scratch: &Path,
    facts: &mut LintFacts,
) -> Result<Option<PathBuf>, String> {
    let mut tracked_configs: BTreeSet<&str> = CONFIGS.into_iter().collect();
    for file in &snapshot.manifest.files {
        for side in file.new.iter().chain(&file.old) {
            let p = side.path.as_str();
            if !p.contains('/') && is_oasdiff_config_name(p) {
                tracked_configs.insert(p);
            }
        }
    }

    let (present_configs, unsafe_config) = match inspect_config(root) {
        Ok(res) => res,
        Err(why) => {
            let tracked: Vec<&str> = tracked_configs.into_iter().collect();
            facts.limitations.extend(changed_config(snapshot, &tracked));
            return Err(format!("{TOOL} configuration invalid: {why}"));
        }
    };
    for c in &present_configs {
        tracked_configs.insert(c.as_str());
    }
    let tracked: Vec<&str> = tracked_configs.into_iter().collect();
    facts.limitations.extend(changed_config(snapshot, &tracked));

    if !unsafe_config {
        facts.config = present_configs;
        return Ok(None);
    }

    let empty = scratch.join("oasdiff-isolated.yaml");
    fs::write(&empty, "{}\n").map_err(|err| format!("{TOOL}: {err}"))?;
    facts.limitations.push(
        "the project's oasdiff configuration references paths outside the repository: \
         default rules were used instead"
            .into(),
    );
    Ok(Some(empty))
}

fn check_pair(
    ctx: &PairContext<'_>,
    index: usize,
    (old_path, new_path): (&RepoPath, &RepoPath),
    facts: &mut LintFacts,
) -> Result<(), String> {
    let head_file = ctx.root.join(new_path.as_str());
    let head_text = fs::read_to_string(&head_file).map_err(|_| {
        format!("{new_path} not materialized on head (secret, too large or not text)")
    })?;
    let (_, base_text) = ctx
        .snapshot
        .blob(SourceSide::DiffBase, old_path)
        .map_err(|err| format!("{old_path} not readable on diff base: {err}"))?;
    if base_text.len() as u64 > MAX_WORKSPACE_BLOB_BYTES {
        return Err(format!(
            "{old_path} exceeds workspace blob limit on diff base"
        ));
    }

    let base_file = ctx
        .scratch
        .join("oasdiff-base")
        .join(index.to_string())
        .join(old_path.as_str());
    if let Some(parent) = base_file.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("{TOOL}: {err}"))?;
    }

    fs::write(&base_file, base_text.as_bytes()).map_err(|err| format!("{TOOL}: {err}"))?;

    let mut args: Vec<String> = ARGS.iter().map(|a| (*a).to_owned()).collect();
    if let Some(cfg) = ctx.isolated_config {
        args.extend(["--config".into(), cfg.display().to_string()]);
    }

    args.push(base_file.display().to_string());
    args.push(head_file.display().to_string());

    let run_scratch = ctx.scratch.join(format!("oasdiff-run-{index}"));
    let out = run::run(ctx.binary, &args, ctx.root, &run_scratch, &[], run::TIMEOUT)
        .map_err(|err| format!("{TOOL}: {err}"))?;

    let stdout = String::from_utf8_lossy(&out.stdout);
    let changes = parse_changes(&stdout, out.status.code()).map_err(|why| {
        let stderr: String = String::from_utf8_lossy(&out.stderr)
            .chars()
            .take(300)
            .collect();
        format!("{TOOL} output not readable ({why}): {stderr}")
    })?;

    for change in changes {
        let line = anchor_line(&change, &head_text);
        let diagnostic = CiDiagnostic {
            code_ref: ctx
                .snapshot
                .code_ref(SourceSide::Head, new_path, line, line)
                .ok(),
            path: new_path.as_str().to_owned(),
            line,
            level: match change.level {
                3.. => "error",
                2 => "warning",
                _ => "note",
            }
            .into(),
            code: (!change.id.is_empty()).then_some(change.id),
            message: format_message(&change.operation, &change.path, &change.text),
        };
        if on_changed_line(ctx.snapshot, new_path.as_str(), line) {
            if !facts.diagnostics.contains(&diagnostic) {
                facts.diagnostics.push(diagnostic);
            }
        } else if !facts.introduced.contains(&diagnostic) {
            facts.introduced.push(diagnostic);
        }
    }
    Ok(())
}

fn parse_changes(text: &str, exit_code: Option<i32>) -> Result<Vec<OasdiffChange>, String> {
    if !matches!(exit_code, Some(0 | 1)) {
        return Err(format!("exit status {exit_code:?}"));
    }

    serde_json::from_str::<Vec<OasdiffChange>>(text.trim()).map_err(|e| e.to_string())
}

fn format_message(operation: &str, path: &str, text: &str) -> String {
    let raw = match (!operation.is_empty(), !path.is_empty()) {
        (true, true) => format!("{operation} {path}: {text}"),
        (false, true) => format!("{path}: {text}"),
        _ => text.to_owned(),
    };
    raw.chars().take(300).collect()
}

/// Resolves a 1-based line in `head_text` for `change`: prefers `revisionSource.line`, otherwise
/// locates the surviving endpoint (`path` + `operation`) or top-level `section`, falling back to 1.
fn anchor_line(change: &OasdiffChange, head_text: &str) -> u32 {
    let lines: Vec<&str> = head_text.lines().collect();
    let max_line = u32::try_from(lines.len().max(1)).unwrap_or(u32::MAX);
    if let Some(line) = change
        .revision_source
        .as_ref()
        .and_then(|s| s.line)
        .filter(|&l| l >= 1)
    {
        return line.min(max_line);
    }

    if !change.path.is_empty()
        && let Some(path_idx) = find_key_line(&lines, 0, lines.len(), &change.path)
    {
        if !change.operation.is_empty() {
            let op_lower = change.operation.to_ascii_lowercase();
            let block_end = lines[path_idx + 1..]
                .iter()
                .position(|l| {
                    let trimmed = l.trim_start();
                    trimmed.starts_with('/')
                        || trimmed.starts_with("\"/")
                        || trimmed.starts_with("'/")
                })
                .map_or(lines.len(), |rel| path_idx + 1 + rel);
            if let Some(op_idx) = find_key_line(&lines, path_idx + 1, block_end, &op_lower) {
                return u32::try_from(op_idx + 1).unwrap_or(1).min(max_line);
            }
        }

        return u32::try_from(path_idx + 1).unwrap_or(1).min(max_line);
    }

    if !change.section.is_empty()
        && let Some(sec_idx) = find_key_line(&lines, 0, lines.len(), &change.section)
    {
        return u32::try_from(sec_idx + 1).unwrap_or(1).min(max_line);
    }

    1
}

fn find_key_line(lines: &[&str], start: usize, end: usize, key: &str) -> Option<usize> {
    let yaml_bare = format!("{key}:");
    let double_quoted = format!("\"{key}\":");
    let single_quoted = format!("'{key}':");
    lines[start..end]
        .iter()
        .position(|line| {
            let trimmed = line.trim_start();
            trimmed.starts_with(&yaml_bare)
                || trimmed.starts_with(&double_quoted)
                || trimmed.starts_with(&single_quoted)
        })
        .map(|rel| start + rel)
}

fn is_oasdiff_config_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with(".oasdiff.") || lower.starts_with("oasdiff.")
}

pub(super) fn inspect_config(root: &Path) -> Result<(Vec<String>, bool), String> {
    let mut configs = BTreeSet::new();
    for cfg in CONFIGS {
        if root.join(cfg).is_file() {
            configs.insert(cfg.to_owned());
        }
    }
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_file())
                && let Some(name) = entry.file_name().to_str()
                && is_oasdiff_config_name(name)
            {
                configs.insert(name.to_owned());
            }
        }
    }

    let mut found = configs.clone();
    for cfg in configs {
        let is_structured = Path::new(&cfg)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| {
                matches!(
                    e.to_ascii_lowercase().as_str(),
                    "yaml" | "yml" | "json" | "toml"
                )
            });
        if !is_structured {
            return Ok((found.into_iter().collect(), true));
        }

        let path = root.join(&cfg);
        let text = fs::read_to_string(&path).map_err(|e| format!("{cfg}: {e}"))?;
        let Some(parsed) = specs::parse_structured_docs(&cfg, &text) else {
            return Ok((found.into_iter().collect(), true));
        };
        let docs = parsed.map_err(|e| format!("{cfg}: {e}"))?;
        for doc in docs {
            match doc {
                serde_json::Value::Null => {}
                serde_json::Value::Object(map) => {
                    for (raw_key, val) in map {
                        let key = raw_key.replace('_', "-").to_ascii_lowercase();
                        if PATH_KEYS.contains(&key.as_str()) && !val.is_null() {
                            let Some(s) = val.as_str() else {
                                return Ok((found.into_iter().collect(), true));
                            };
                            let Some(rel) = specs::repo_rel(s) else {
                                return Ok((found.into_iter().collect(), true));
                            };
                            if root.join(&rel).is_file() {
                                found.insert(rel);
                            }
                        }
                    }
                }
                _ => return Err(format!("{cfg}: expected a mapping")),
            }
        }
    }
    Ok((found.into_iter().collect(), false))
}

fn new_facts(snapshot: &LocalSnapshot, files: Vec<String>) -> LintFacts {
    LintFacts {
        schema_version: SchemaVersion,
        source_snapshot_id: snapshot.snapshot.id.clone(),
        side: SourceSide::Head,
        producer: Producer {
            name: TOOL.into(),
            version: tools::sole_pinned(TOOL)
                .map_or_else(|_| "unpinned".into(), |t| t.version.clone()),
            config_hash: canonical_sha256(&json!(ARGS)).ok(),
        },
        status: BackendStatus::Ready,
        files,
        config: Vec::new(),
        diagnostics: Vec::new(),
        introduced: Vec::new(),
        limitations: Vec::new(),
    }
}

fn failed(mut facts: LintFacts, status: BackendStatus, why: String) -> LintFacts {
    facts.status = status;
    facts.diagnostics.clear();
    facts.introduced.clear();
    facts.limitations.push(why);
    facts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oasdiff_json_parses_and_rejects_empty_or_error_exits() {
        let raw = r#"[{"id":"response-property-type-changed","text":"changed","level":3,"operation":"GET","path":"/users","section":"paths","revisionSource":{"line":12}}]"#;
        let changes = parse_changes(raw, Some(0)).expect("valid json");
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].id, "response-property-type-changed");
        assert_eq!(parse_changes("[]", Some(0)).expect("clean").len(), 0);
        assert!(parse_changes("", Some(0)).is_err());
        assert!(parse_changes("[]", Some(102)).is_err());
    }

    #[test]
    fn anchor_line_falls_back_to_operation_or_section_when_revision_source_missing() {
        let head = "openapi: 3.0.3\ninfo:\n  title: API\n  version: 1.0.0\npaths:\n  /users:\n    get:\n      responses:\n        '200':\n          description: ok\n";
        let removed_prop = OasdiffChange {
            id: "response-required-property-removed".into(),
            text: "removed".into(),
            level: 3,
            operation: "GET".into(),
            path: "/users".into(),
            section: "paths".into(),
            revision_source: None,
        };
        assert_eq!(anchor_line(&removed_prop, head), 7);

        let removed_path = OasdiffChange {
            id: "api-path-removed-without-deprecation".into(),
            text: "removed path".into(),
            level: 3,
            operation: "GET".into(),
            path: "/legacy".into(),
            section: "paths".into(),
            revision_source: None,
        };
        assert_eq!(anchor_line(&removed_path, head), 5);
    }
}
