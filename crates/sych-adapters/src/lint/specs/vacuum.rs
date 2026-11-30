//! `vacuum.conf` / `vacuum.conf.*` Viper configuration and Spectral/`vacuum` ruleset inspection.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde_json::Value;

use super::{parse_yaml_docs, repo_rel, repo_rel_from};
use crate::git::LocalSnapshot;

/// Configuration filenames Go Viper (`SetConfigName("vacuum.conf")` + `SetConfigType("yaml")`)
/// discovers in the workspace root when `--config` is not passed, including bare `vacuum.conf`.
pub(in crate::lint) const VACUUM_CONFIGS: [&str; 13] = [
    "vacuum.conf",
    "vacuum.conf.yaml",
    "vacuum.conf.yml",
    "vacuum.conf.json",
    "vacuum.conf.toml",
    "vacuum.conf.ini",
    "vacuum.conf.properties",
    "vacuum.conf.props",
    "vacuum.conf.prop",
    "vacuum.conf.hcl",
    "vacuum.conf.tfvars",
    "vacuum.conf.dotenv",
    "vacuum.conf.env",
];

fn is_vacuum_config_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "vacuum.conf" || lower.starts_with("vacuum.conf.")
}

/// Returns declared `configs` plus any root-level case-variant `vacuum.conf*` paths touched in
/// `snapshot` when `tool == "vacuum"`.
pub(in crate::lint) fn tracked_configs_for<'a>(
    tool: &str,
    configs: &[&'a str],
    snapshot: &'a LocalSnapshot,
) -> Vec<&'a str> {
    let mut tracked = configs.to_vec();
    if tool == "vacuum" {
        for file in &snapshot.manifest.files {
            for side in file.new.iter().chain(&file.old) {
                let p = side.path.as_str();
                if !p.contains('/') && is_vacuum_config_name(p) && !tracked.contains(&p) {
                    tracked.push(p);
                }
            }
        }
    }

    tracked
}

fn is_yaml_config_variant(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "vacuum.conf"
        || matches!(
            Path::new(&lower).extension().and_then(|e| e.to_str()),
            Some("yaml" | "yml" | "json")
        )
}

fn is_builtin_ruleset(target: &str) -> bool {
    let Some(rest) = target
        .strip_prefix("spectral:")
        .or_else(|| target.strip_prefix("vacuum:"))
    else {
        return false;
    };
    !rest.is_empty()
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Inspects `vacuum.conf` / `vacuum.conf.*` in `root`:
/// - `Ok((in_repo_config_files, false))` when all present configs and transitive rulesets are safe;
/// - `Ok((in_repo_config_files, true))` when isolation via `--config` is needed;
/// - `Err(reason)` when a config or referenced ruleset fails to read or parse (fail-closed
///   `LINT_UNAVAILABLE`, never invoking `vacuum` un-isolated on malformed or ambiguous YAML).
pub(in crate::lint) fn inspect_vacuum_config(root: &Path) -> Result<(Vec<String>, bool), String> {
    let mut configs = BTreeSet::new();
    for cfg in VACUUM_CONFIGS {
        if root.join(cfg).is_file() {
            configs.insert(cfg.to_owned());
        }
    }
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_file())
                && let Some(name) = entry.file_name().to_str()
                && is_vacuum_config_name(name)
            {
                configs.insert(name.to_owned());
            }
        }
    }

    if configs.is_empty() {
        return Ok((Vec::new(), false));
    }

    let mut files = configs.clone();
    let mut visited_rulesets = BTreeSet::new();
    for cfg in configs {
        if !is_yaml_config_variant(&cfg) {
            // `vacuum` sets `viper.SetConfigType("yaml")`, so non-YAML/JSON extensions (`.toml`,
            // `.ini`, `.hcl`, `.env`, etc.) are isolated unconditionally.
            return Ok((files.into_iter().collect(), true));
        }

        let conf_path = root.join(&cfg);
        let text = fs::read_to_string(&conf_path).map_err(|e| format!("{cfg}: {e}"))?;
        // `vacuum` decodes every `vacuum.conf*` file as YAML (`viper.SetConfigType("yaml")`),
        // which also covers valid JSON. Any YAML parse failure fails closed with `Err`.
        let docs = parse_yaml_docs(&text).map_err(|e| format!("invalid {cfg}: {e}"))?;
        for doc in docs {
            match doc {
                Value::Null => {}
                Value::Object(map) => {
                    if inspect_vacuum_map(root, &map, &mut files, &mut visited_rulesets, 0)? {
                        return Ok((files.into_iter().collect(), true));
                    }
                }
                _ => return Err(format!("invalid {cfg}: expected a YAML mapping")),
            }
        }
    }

    Ok((files.into_iter().collect(), false))
}

fn inspect_vacuum_map(
    root: &Path,
    map: &serde_json::Map<String, Value>,
    files: &mut BTreeSet<String>,
    visited_rulesets: &mut BTreeSet<String>,
    depth: usize,
) -> Result<bool, String> {
    if depth > 8 {
        return Ok(true);
    }

    for (raw_key, val) in map {
        if val.is_null() {
            continue;
        }

        let normalized = raw_key.replace('_', "-").to_ascii_lowercase();
        if normalized == "lint" {
            let Some(sub_map) = val.as_object() else {
                return Ok(true);
            };
            if inspect_vacuum_map(root, sub_map, files, visited_rulesets, depth + 1)? {
                return Ok(true);
            }

            continue;
        }

        let key = normalized.strip_prefix("lint.").unwrap_or(&normalized);
        let unsafe_entry = match key {
            "functions" | "functions-dir" | "functionsdir" | "output" | "globbed-files" => true,
            "allow-http" | "allow-private-networks" | "fix" | "openlint" => {
                val != &Value::Bool(false)
            }
            "ruleset" => {
                let Some(s) = val.as_str() else {
                    return Ok(true);
                };
                if is_builtin_ruleset(s) {
                    false
                } else {
                    let Some(rel) = repo_rel(s) else {
                        return Ok(true);
                    };
                    inspect_ruleset_file(root, &rel, files, visited_rulesets)?
                }
            }
            "ignore-file" => inspect_path_or_array(root, val, files),
            "base" | "ca-file" | "cert-file" | "key-file" | "changes" | "original"
            | "breaking-config" | "fix-file" | "fix-policy" => {
                inspect_single_path(root, val, files)
            }
            _ => false,
        };
        if unsafe_entry {
            return Ok(true);
        }
    }
    Ok(false)
}

fn inspect_single_path(root: &Path, val: &Value, files: &mut BTreeSet<String>) -> bool {
    let Some(s) = val.as_str() else {
        return true;
    };
    let Some(rel) = repo_rel(s) else {
        return true;
    };
    if root.join(&rel).is_file() {
        files.insert(rel);
    }

    false
}

fn inspect_path_or_array(root: &Path, val: &Value, files: &mut BTreeSet<String>) -> bool {
    match val {
        Value::String(_) => inspect_single_path(root, val, files),
        Value::Array(items) => items
            .iter()
            .any(|item| inspect_single_path(root, item, files)),
        _ => true,
    }
}

fn inspect_ruleset_file(
    root: &Path,
    rel: &str,
    files: &mut BTreeSet<String>,
    visited: &mut BTreeSet<String>,
) -> Result<bool, String> {
    let Some(ext) = Path::new(rel).extension().and_then(|e| e.to_str()) else {
        return Ok(true);
    };
    if !matches!(ext.to_ascii_lowercase().as_str(), "yaml" | "yml" | "json") {
        // Isolate `.js`, `.cjs`, `.mjs`, `.so`, and other executable/unparsed ruleset extensions.
        return Ok(true);
    }

    if !visited.insert(rel.to_owned()) {
        return Ok(false);
    }

    if visited.len() > 64 {
        return Ok(true);
    }

    let ruleset_file = root.join(rel);
    if !ruleset_file.is_file() {
        return Err(format!("ruleset {rel} not found"));
    }

    files.insert(rel.to_owned());

    let rs_text = fs::read_to_string(&ruleset_file).map_err(|e| format!("ruleset {rel}: {e}"))?;
    let docs = parse_yaml_docs(&rs_text).map_err(|e| format!("invalid ruleset {rel}: {e}"))?;
    let parent_dir = rel.rsplit_once('/').map_or("", |(dir, _)| dir);
    for doc in docs {
        match doc {
            Value::Null => {}
            Value::Object(map) => {
                if inspect_ruleset_map(root, parent_dir, &map, files, visited, 0)? {
                    return Ok(true);
                }
            }
            _ => return Err(format!("invalid ruleset {rel}: expected a YAML mapping")),
        }
    }
    Ok(false)
}

fn inspect_ruleset_map(
    root: &Path,
    parent_dir: &str,
    map: &serde_json::Map<String, Value>,
    files: &mut BTreeSet<String>,
    visited: &mut BTreeSet<String>,
    depth: usize,
) -> Result<bool, String> {
    if depth > 8 {
        return Ok(true);
    }

    for (raw_key, val) in map {
        if val.is_null() {
            continue;
        }

        let key = raw_key.replace('_', "-").to_ascii_lowercase();
        match key.as_str() {
            "functions" | "functions-dir" | "functionsdir" => return Ok(true),
            "extends" => {
                if inspect_extends_value(root, parent_dir, val, files, visited)? {
                    return Ok(true);
                }
            }
            "overrides" => {
                let Some(items) = val.as_array() else {
                    return Ok(true);
                };
                for item in items {
                    let Some(ov_map) = item.as_object() else {
                        return Ok(true);
                    };
                    if inspect_ruleset_map(root, parent_dir, ov_map, files, visited, depth + 1)? {
                        return Ok(true);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(false)
}

fn inspect_extends_value(
    root: &Path,
    parent_dir: &str,
    val: &Value,
    files: &mut BTreeSet<String>,
    visited: &mut BTreeSet<String>,
) -> Result<bool, String> {
    let Some(targets) = extract_extends_targets(val) else {
        return Ok(true);
    };
    for target in targets {
        if is_builtin_ruleset(target) {
            continue;
        }

        let Some(child_rel) = repo_rel_from(parent_dir, target) else {
            return Ok(true);
        };
        if inspect_ruleset_file(root, &child_rel, files, visited)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn extract_extends_targets(val: &Value) -> Option<Vec<&str>> {
    match val {
        Value::String(s) => Some(vec![s.as_str()]),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(s) => out.push(s.as_str()),
                    Value::Array(tuple) if matches!(tuple.len(), 1 | 2) => {
                        let target = tuple.first()?.as_str()?;
                        if tuple.get(1).is_some_and(|m| !m.is_string()) {
                            return None;
                        }

                        out.push(target);
                    }
                    _ => return None,
                }
            }
            Some(out)
        }
        _ => None,
    }
}
