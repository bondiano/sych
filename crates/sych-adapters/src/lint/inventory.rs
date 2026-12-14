//! The linter rules a repository's own configuration turns on, so that `sych config bootstrap`
//! does not restate them as review rules: Cargo `[lints]` and `clippy.toml`, `ESLint` (legacy
//! and flat configs, `package.json`) and oxlint, golangci-lint. Read as text; nothing is executed.

use serde_json::Value;
use sych_core::bootstrap::LintRule;

const FLAT: &[&str] = &["js", "mjs", "cjs", "ts", "mts", "cts"];

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Whether `path` is a linter configuration that [`rules`] reads.
pub fn is_config(path: &str) -> bool {
    let name = file_name(path);
    matches!(
        name,
        "Cargo.toml"
            | "clippy.toml"
            | ".clippy.toml"
            | ".eslintrc"
            | ".eslintrc.json"
            | ".eslintrc.yml"
            | ".eslintrc.yaml"
            | "package.json"
            | ".oxlintrc.json"
            | ".golangci.yml"
            | ".golangci.yaml"
            | ".golangci.toml"
            | ".golangci.json"
    ) || name
        .strip_prefix("eslint.config.")
        .is_some_and(|ext| FLAT.contains(&ext))
}

fn value(name: &str, text: &str) -> Option<Value> {
    match name.rsplit_once('.').map(|(_, ext)| ext) {
        Some("toml") => toml::from_str(text).ok(),
        Some("json") => serde_json::from_str(text).ok(),
        // `.eslintrc` is JSON or YAML; JSON is YAML.
        _ => serde_saphyr::from_str(text).ok(),
    }
}

fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// `[lints.<tool>]` and `[workspace.lints.<tool>]`; `allow` turns nothing on.
fn cargo(doc: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for lints in [doc.get("lints"), doc.pointer("/workspace/lints")]
        .into_iter()
        .flatten()
    {
        for (tool, table) in lints.as_object().into_iter().flatten() {
            for (name, setting) in table.as_object().into_iter().flatten() {
                let level = (setting.as_str()).or_else(|| setting.get("level")?.as_str());
                let Some(level) = level.filter(|l| *l != "allow") else {
                    continue;
                };
                let name = if tool == "rust" {
                    name.clone()
                } else {
                    format!("{tool}::{name}")
                };
                out.push((name, level.to_owned()));
            }
        }
    }
    out
}

/// Each `disallowed-*` path as the lint it configures; other keys with their value.
fn clippy(doc: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (key, setting) in doc.as_object().into_iter().flatten() {
        match setting.as_array() {
            Some(items) if key.starts_with("disallowed-") => {
                let lint = format!("clippy::{}", key.replace('-', "_"));
                for item in items {
                    let path = (item.as_str()).or_else(|| item.get("path")?.as_str());
                    if let Some(path) = path {
                        out.push((lint.clone(), path.to_owned()));
                    }
                }
            }
            _ => out.extend(scalar(setting).map(|v| (key.clone(), v))),
        }
    }
    out
}

/// An `ESLint` or oxlint `rules` object: `"off"` (`false` once YAML reads it) and `0` turn
/// nothing on.
fn eslint(rules: Option<&Value>) -> Vec<(String, String)> {
    let level = |setting: &Value| {
        let first = setting
            .as_array()
            .and_then(|a| a.first())
            .unwrap_or(setting);
        match scalar(first)?.as_str() {
            "off" | "false" | "0" => None,
            "1" => Some("warn".to_owned()),
            "2" => Some("error".to_owned()),
            other => Some(other.to_owned()),
        }
    };
    (rules.and_then(Value::as_object).into_iter().flatten())
        .filter_map(|(name, setting)| Some((name.clone(), level(setting)?)))
        .collect()
}

/// shortcut: an `ESLint` flat config is code; this reads its literal `name: "error"|"warn"` pairs,
/// so rules it builds in code (spreads of shared presets, loops) are missed. Evaluate the config
/// in a sandbox if that ever matters.
fn flat(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (colon, _) in text.match_indices(':') {
        let after = text[colon + 1..].trim_start();
        let after = after.strip_prefix('[').map_or(after, str::trim_start);
        let Some(level) = ["\"error\"", "'error'", "\"warn\"", "'warn'"]
            .into_iter()
            .find(|l| after.starts_with(l))
        else {
            continue;
        };
        let before = text[..colon].trim_end();
        let name = if let Some(quote @ ('"' | '\'')) = before.chars().last() {
            let inner = &before[..before.len() - 1];
            inner.rfind(quote).map(|i| &inner[i + 1..])
        } else {
            let word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
            Some(&before[before.trim_end_matches(word).len()..])
        };
        if let Some(name) = name.filter(|n| !n.is_empty()) {
            out.push((name.to_owned(), level.trim_matches(['"', '\'']).to_owned()));
        }
    }
    out
}

/// `linters.enable`, and `linters.default` (v2) or `enable-all` (v1) when it turns on more.
fn golangci(doc: &Value) -> Vec<(String, String)> {
    let linters = doc.get("linters");
    let mut out: Vec<(String, String)> = (linters.and_then(|l| l.get("enable")))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|name| (name.to_owned(), "enabled".to_owned()))
        .collect();
    if let Some(default) = linters
        .and_then(|l| l.get("default")?.as_str())
        .filter(|d| *d != "none")
    {
        out.push(("linters.default".to_owned(), default.to_owned()));
    }

    if linters.and_then(|l| l.get("enable-all")) == Some(&Value::Bool(true)) {
        out.push(("linters.enable-all".to_owned(), "true".to_owned()));
    }

    out
}

/// The rules `text`, the linter configuration at `path`, turns on; an unreadable file has none.
pub fn rules(path: &str, text: &str) -> Vec<LintRule> {
    let name = file_name(path);
    let found = if name.starts_with("eslint.config.") {
        flat(text)
    } else {
        let Some(doc) = value(name, text) else {
            return Vec::new();
        };
        match name {
            "Cargo.toml" => cargo(&doc),
            "clippy.toml" | ".clippy.toml" => clippy(&doc),
            "package.json" => eslint(doc.pointer("/eslintConfig/rules")),
            _ if name.starts_with(".golangci.") => golangci(&doc),
            _ => eslint(doc.get("rules")),
        }
    };
    found
        .into_iter()
        .map(|(name, level)| LintRule {
            source: path.to_owned(),
            name,
            level,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(path: &str, text: &str) -> Vec<(String, String)> {
        rules(path, text)
            .into_iter()
            .map(|r| (r.name, r.level))
            .collect()
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        (expected.iter())
            .map(|(n, l)| ((*n).to_owned(), (*l).to_owned()))
            .collect()
    }

    #[test]
    fn cargo_and_clippy_configs_list_what_they_turn_on() {
        let cargo = "[workspace.lints.rust]\nunsafe_code = \"forbid\"\n\
                     [workspace.lints.clippy]\nunwrap_used = \"deny\"\n\
                     pedantic = { level = \"warn\", priority = -1 }\nexpect_used = \"allow\"\n\
                     [lints]\nworkspace = true\n";
        assert_eq!(
            found("Cargo.toml", cargo),
            pairs(&[
                ("clippy::pedantic", "warn"),
                ("clippy::unwrap_used", "deny"),
                ("unsafe_code", "forbid"),
            ])
        );
        let clippy = "too-many-arguments-threshold = 5\n\
                      disallowed-methods = [\"std::env::var\", { path = \"std::process::exit\", reason = \"no\" }]\n";
        assert_eq!(
            found("crates/x/clippy.toml", clippy),
            pairs(&[
                ("clippy::disallowed_methods", "std::env::var"),
                ("clippy::disallowed_methods", "std::process::exit"),
                ("too-many-arguments-threshold", "5"),
            ])
        );
        assert!(is_config("crates/x/Cargo.toml") && is_config("web/eslint.config.mjs"));
        assert!(!is_config("eslint.config.json") && !is_config("src/main.rs"));
    }

    #[test]
    fn eslint_oxlint_and_golangci_configs_list_what_they_turn_on() {
        let legacy = "rules:\n  no-console: error\n  eqeqeq: [2, always]\n  no-debugger: off\n";
        assert_eq!(
            found(".eslintrc.yml", legacy),
            pairs(&[("eqeqeq", "error"), ("no-console", "error")])
        );
        let package = r#"{"name": "web", "eslintConfig": {"rules": {"no-var": 1}}}"#;
        assert_eq!(
            found("web/package.json", package),
            pairs(&[("no-var", "warn")])
        );
        assert_eq!(found("package.json", r#"{"name": "web"}"#), []);
        let oxlint = r#"{"rules": {"no-unused-vars": ["warn", {}], "eqeqeq": "off"}}"#;
        assert_eq!(
            found(".oxlintrc.json", oxlint),
            pairs(&[("no-unused-vars", "warn")])
        );
        let flat_config = "export default [{ languageOptions: { ecmaVersion: 2022 },\n  rules: {\n\
                           'no-console': 'warn', eqeqeq: [\"error\", \"always\"],\n\
                           '@typescript-eslint/no-explicit-any': 'error' } }];\n";
        assert_eq!(
            found("eslint.config.js", flat_config),
            pairs(&[
                ("no-console", "warn"),
                ("eqeqeq", "error"),
                ("@typescript-eslint/no-explicit-any", "error"),
            ])
        );
        let golangci =
            "version: \"2\"\nlinters:\n  default: standard\n  enable: [errcheck, gosec]\n";
        assert_eq!(
            found(".golangci.yml", golangci),
            pairs(&[
                ("errcheck", "enabled"),
                ("gosec", "enabled"),
                ("linters.default", "standard"),
            ])
        );
        let golangci_none = "version: \"2\"\nlinters:\n  default: none\n  enable: [errcheck]\n";
        assert_eq!(
            found(".golangci.yml", golangci_none),
            pairs(&[("errcheck", "enabled")])
        );
        assert_eq!(found(".golangci.yml", ": not yaml: ["), []);
    }
}
