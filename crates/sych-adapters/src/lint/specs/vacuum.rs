//! `vacuum.conf.*` Viper configuration and Spectral/`vacuum` ruleset inspection.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde_json::Value;

use super::{parse_structured_docs, parse_yaml_docs, repo_rel, repo_rel_from};

/// Configuration filenames Go Viper (`SetConfigName("vacuum.conf")`) discovers in the workspace
/// root when `--config` is not passed.
pub(in crate::lint) const VACUUM_CONFIGS: [&str; 12] = [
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

/// Inspects `vacuum.conf.*` in `root`: returns `(in_repo_config_files, needs_isolation)`.
/// Isolation triggers when any Viper config (including its `lint` sub-object) or transitive local
/// ruleset loads custom Go/JS functions or JS rulesets, enables HTTP/private network access or
/// `openlint`/`fix`/`output`/`globbed-files`, uses escaping/env/tilde paths, or sits in an
/// unparsed Viper config format.
pub(in crate::lint) fn inspect_vacuum_config(root: &Path) -> (Vec<String>, bool) {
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
                && name.to_ascii_lowercase().starts_with("vacuum.conf.")
            {
                configs.insert(name.to_owned());
            }
        }
    }

    if configs.is_empty() {
        return (Vec::new(), false);
    }

    let mut files = configs.clone();
    let mut visited_rulesets = BTreeSet::new();
    for cfg in configs {
        let conf_path = root.join(&cfg);
        let Ok(text) = fs::read_to_string(&conf_path) else {
            if !is_structured_ext(&cfg) {
                return (files.into_iter().collect(), true);
            }

            continue;
        };
        let Some(parsed) = parse_structured_docs(&cfg, &text) else {
            return (files.into_iter().collect(), true);
        };
        let Ok(docs) = parsed else {
            // Keep genuine syntax errors un-isolated so `vacuum` exits non-zero (`LINT_UNAVAILABLE`).
            continue;
        };
        for doc in docs {
            let Value::Object(map) = doc else {
                continue;
            };
            if inspect_vacuum_map(root, &map, &mut files, &mut visited_rulesets, 0) {
                return (files.into_iter().collect(), true);
            }
        }
    }

    (files.into_iter().collect(), false)
}

fn is_structured_ext(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "yaml" | "yml" | "json" | "toml"
            )
        })
}

fn inspect_vacuum_map(
    root: &Path,
    map: &serde_json::Map<String, Value>,
    files: &mut BTreeSet<String>,
    visited_rulesets: &mut BTreeSet<String>,
    depth: usize,
) -> bool {
    if depth > 8 {
        return true;
    }

    for (raw_key, val) in map {
        if val.is_null() {
            continue;
        }

        let normalized = raw_key.replace('_', "-").to_ascii_lowercase();
        if normalized == "lint" {
            let Some(sub_map) = val.as_object() else {
                return true;
            };
            if inspect_vacuum_map(root, sub_map, files, visited_rulesets, depth + 1) {
                return true;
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
                    return true;
                };
                !is_builtin_ruleset(s)
                    && repo_rel(s)
                        .is_none_or(|rel| inspect_ruleset_file(root, &rel, files, visited_rulesets))
            }
            "ignore-file" => inspect_path_or_array(root, val, files),
            "base" | "ca-file" | "cert-file" | "key-file" | "changes" | "original"
            | "breaking-config" | "fix-file" | "fix-policy" => {
                inspect_single_path(root, val, files)
            }
            _ => false,
        };
        if unsafe_entry {
            return true;
        }
    }
    false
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
) -> bool {
    let Some(ext) = Path::new(rel).extension().and_then(|e| e.to_str()) else {
        return true;
    };
    let is_json = if ext.eq_ignore_ascii_case("json") {
        true
    } else if ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml") {
        false
    } else {
        // Reject `.js`, `.cjs`, `.mjs`, `.so`, and other executable/unparsed ruleset extensions.
        return true;
    };

    if !visited.insert(rel.to_owned()) {
        return false;
    }

    if visited.len() > 64 {
        return true;
    }

    let ruleset_file = root.join(rel);
    if !ruleset_file.is_file() {
        return false;
    }

    files.insert(rel.to_owned());

    let Ok(rs_text) = fs::read_to_string(&ruleset_file) else {
        return true;
    };
    let docs = if is_json {
        serde_json::from_str::<Value>(&rs_text)
            .map(|v| vec![v])
            .map_err(|_| ())
    } else {
        parse_yaml_docs(&rs_text).map_err(|_| ())
    };
    let Ok(docs) = docs else {
        return false;
    };

    let parent_dir = rel.rsplit_once('/').map_or("", |(dir, _)| dir);
    for doc in docs {
        let Value::Object(map) = doc else {
            continue;
        };
        if inspect_ruleset_map(root, parent_dir, &map, files, visited, 0) {
            return true;
        }
    }
    false
}

fn inspect_ruleset_map(
    root: &Path,
    parent_dir: &str,
    map: &serde_json::Map<String, Value>,
    files: &mut BTreeSet<String>,
    visited: &mut BTreeSet<String>,
    depth: usize,
) -> bool {
    if depth > 8 {
        return true;
    }

    for (raw_key, val) in map {
        if val.is_null() {
            continue;
        }

        let key = raw_key.replace('_', "-").to_ascii_lowercase();
        let unsafe_entry = match key.as_str() {
            "functions" | "functions-dir" | "functionsdir" => true,
            "extends" => inspect_extends_value(root, parent_dir, val, files, visited),
            "overrides" => val.as_array().is_none_or(|items| {
                items.iter().any(|item| {
                    item.as_object().is_none_or(|ov_map| {
                        inspect_ruleset_map(root, parent_dir, ov_map, files, visited, depth + 1)
                    })
                })
            }),
            _ => false,
        };
        if unsafe_entry {
            return true;
        }
    }
    false
}

fn inspect_extends_value(
    root: &Path,
    parent_dir: &str,
    val: &Value,
    files: &mut BTreeSet<String>,
    visited: &mut BTreeSet<String>,
) -> bool {
    let Some(targets) = extract_extends_targets(val) else {
        return true;
    };
    for target in targets {
        if is_builtin_ruleset(target) {
            continue;
        }

        let Some(child_rel) = repo_rel_from(parent_dir, target) else {
            return true;
        };
        if inspect_ruleset_file(root, &child_rel, files, visited) {
            return true;
        }
    }
    false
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
