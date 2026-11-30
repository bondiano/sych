//! Selection and configuration inspection for PostgreSQL migrations (`squawk`) and API
//! specifications (`vacuum`, `oasdiff`).

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::Value;
use sych_core::db_schema::SqlDialect;
use sych_core::{RepoPath, SourceSide};

use crate::db_schema::sql_parse::infer_dialect_from_sql;
use crate::git::LocalSnapshot;

/// Configuration filenames Go Viper (`SetConfigName("vacuum.conf")`) discovers in the workspace
/// root when `--config` is not passed.
pub(super) const VACUUM_CONFIGS: [&str; 12] = [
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

/// Non-PostgreSQL dialect path markers that disqualify a `.sql` migration from `squawk`.
const NON_POSTGRES_MARKERS: [&str; 10] = [
    "sqlite",
    "mysql",
    "mariadb",
    "clickhouse",
    "mssql",
    "sqlserver",
    "oracle",
    "snowflake",
    "bigquery",
    "duckdb",
];

/// API specification family detected from top-level document keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SpecKind {
    /// `OpenAPI` 3.x or Swagger / `OpenAPI` 2.0.
    OpenApi,
    /// `AsyncAPI` 3.x (`vacuum` supports `AsyncAPI` 3.0+; `oasdiff` targets `OpenAPI` only).
    AsyncApi3,
}

/// Whether `path` is a candidate PostgreSQL migration path by directory and filename alone.
pub(super) fn is_postgres_migration_path(path: &str) -> bool {
    if !Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("sql"))
    {
        return false;
    }

    let lower = path.to_ascii_lowercase();
    if NON_POSTGRES_MARKERS.iter().any(|m| lower.contains(m)) {
        return false;
    }

    let file = lower.rsplit('/').next().unwrap_or(&lower);
    if file.starts_with("seed")
        || lower.starts_with("fixtures/")
        || lower.contains("/fixtures/")
        || lower.starts_with("testdata/")
        || lower.contains("/testdata/")
        || lower.starts_with("tests/")
        || lower.contains("/tests/")
    {
        return false;
    }

    lower.starts_with("migrations/")
        || lower.contains("/migrations/")
        || lower.starts_with("migrate/")
        || lower.contains("/migrate/")
        || lower.starts_with("drizzle/")
        || lower.contains("/drizzle/")
        || lower.starts_with("alembic/")
        || lower.contains("/alembic/")
}

/// Whether `path` on `HEAD` is a PostgreSQL migration SQL file: matches a migration directory,
/// carries no non-PostgreSQL path marker, and contains no SQLite/MySQL DDL dialect cues.
pub(super) fn is_postgres_migration(snapshot: &LocalSnapshot, path: &str) -> bool {
    if !is_postgres_migration_path(path) {
        return false;
    }

    let lower = path.to_ascii_lowercase();
    if lower.contains("postgres") || lower.starts_with("pg/") || lower.contains("/pg/") {
        return true;
    }

    let Ok(repo_path) = path.parse::<RepoPath>() else {
        return false;
    };
    let Ok((_, text)) = snapshot.blob(SourceSide::Head, &repo_path) else {
        // Unreadable or oversized blobs stay selected so `lint::collect` records the limitation.
        return true;
    };
    infer_dialect_from_sql(&text) == SqlDialect::Postgres
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SpecVersion {
    Text(String),
    Number(f64),
}

impl SpecVersion {
    fn is_major(&self, major: u8) -> bool {
        match self {
            Self::Text(s) => {
                let prefix = format!("{major}.");
                s == major.to_string().as_str() || s.starts_with(&prefix)
            }
            Self::Number(n) => {
                let lo = f64::from(major);
                (*n >= lo) && (*n < lo + 1.0)
            }
        }
    }
}

/// Matches any JSON/YAML mapping/object while rejecting scalars and sequences without allocating.
#[derive(Deserialize)]
struct SpecMap {}

#[derive(Deserialize, Default)]
struct SpecHeader {
    openapi: Option<SpecVersion>,
    swagger: Option<SpecVersion>,
    asyncapi: Option<SpecVersion>,
    info: Option<SpecMap>,
    paths: Option<SpecMap>,
    webhooks: Option<SpecMap>,
    components: Option<SpecMap>,
    channels: Option<SpecMap>,
    operations: Option<SpecMap>,
    definitions: Option<SpecMap>,
}

fn is_spec_extension(path: &str) -> Option<bool> {
    if path.starts_with(".github/workflows/") {
        return None;
    }

    let name = path.rsplit('/').next().unwrap_or(path);
    if matches!(name, "pnpm-lock.yaml" | "package-lock.json") {
        return None;
    }

    let ext = Path::new(path).extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("json") {
        Some(true)
    } else if ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml") {
        Some(false)
    } else {
        None
    }
}

fn parse_yaml<T: DeserializeOwned>(text: &str) -> Result<T, serde_saphyr::Error> {
    let options = serde_saphyr::options! {
        with_snippet: false,
        strict_booleans: true,
        leading_zero_numbers_as_strings: true,
        non_finite_float_policy: serde_saphyr::NonFiniteFloatPolicy::PassThrough,
        budget: serde_saphyr::budget! {
            max_nodes: 1_000_000,
            max_events: 4_000_000,
        },
    };
    serde_saphyr::from_str_with_options(text, options)
}

fn parse_yaml_docs(text: &str) -> Result<Vec<Value>, serde_saphyr::Error> {
    let options = serde_saphyr::options! {
        with_snippet: false,
        strict_booleans: true,
        leading_zero_numbers_as_strings: true,
        non_finite_float_policy: serde_saphyr::NonFiniteFloatPolicy::PassThrough,
        budget: serde_saphyr::budget! {
            max_documents: 64,
            max_nodes: 1_000_000,
            max_events: 4_000_000,
        },
    };
    serde_saphyr::from_multiple_with_options(text, options)
}

/// Parses `text` at `path` into untyped documents: returns `None` if `path` uses an unsupported
/// format, `Some(Err(()))` on a genuine syntax error, and `Some(Ok(docs))` when parsed.
pub(super) fn parse_structured_docs(path: &str, text: &str) -> Option<Result<Vec<Value>, ()>> {
    let ext = Path::new(path).extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("json") {
        Some(
            serde_json::from_str::<Value>(text)
                .map(|v| vec![v])
                .map_err(|_| ()),
        )
    } else if ext.eq_ignore_ascii_case("toml") {
        Some(
            toml::from_str::<Value>(text)
                .map(|v| vec![v])
                .map_err(|_| ()),
        )
    } else if ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml") {
        Some(parse_yaml_docs(text).map_err(|_| ()))
    } else {
        None
    }
}

/// Parses `text` at `path`: `Ok(Some(kind))` for a recognized API spec, `Ok(None)` for valid
/// JSON/YAML that is not a supported spec, and `Err(())` when `text` is syntactically broken.
fn parse_spec_text(path: &str, text: &str) -> Result<Option<SpecKind>, ()> {
    let is_json = is_spec_extension(path).ok_or(())?;
    if !text.contains("openapi") && !text.contains("swagger") && !text.contains("asyncapi") {
        let syntactically_valid = if is_json {
            serde_json::from_str::<IgnoredAny>(text).is_ok()
        } else {
            parse_yaml::<IgnoredAny>(text).is_ok()
        };
        return if syntactically_valid {
            Ok(None)
        } else {
            Err(())
        };
    }

    let header: SpecHeader = if is_json {
        serde_json::from_str(text).map_err(|_| ())?
    } else {
        parse_yaml(text).map_err(|_| ())?
    };

    if header.openapi.as_ref().is_some_and(|v| v.is_major(3))
        && (header.info.is_some()
            || header.paths.is_some()
            || header.webhooks.is_some()
            || header.components.is_some())
    {
        return Ok(Some(SpecKind::OpenApi));
    }

    if header.swagger.as_ref().is_some_and(|v| v.is_major(2))
        && (header.info.is_some() || header.paths.is_some() || header.definitions.is_some())
    {
        return Ok(Some(SpecKind::OpenApi));
    }

    if header.asyncapi.as_ref().is_some_and(|v| v.is_major(3))
        && (header.info.is_some()
            || header.channels.is_some()
            || header.operations.is_some()
            || header.components.is_some())
    {
        return Ok(Some(SpecKind::AsyncApi3));
    }

    Ok(None)
}

/// Classifies standalone `text` at `path` when it is syntactically valid.
pub(super) fn classify_spec_text(path: &str, text: &str) -> Option<SpecKind> {
    parse_spec_text(path, text).ok().flatten()
}

/// Classifies `head_path` on `HEAD`; if `HEAD` is no longer a recognized spec (broken syntax,
/// emptied file, or stripped version/sections), falls back to its `DIFF_BASE` counterpart so
/// `vacuum` and `oasdiff` report diagnostics or `LINT_UNAVAILABLE` instead of skipping it.
pub(super) fn spec_kind(snapshot: &LocalSnapshot, head_path: &str) -> Option<SpecKind> {
    is_spec_extension(head_path)?;
    let repo_path: RepoPath = head_path.parse().ok()?;
    if let Ok((_, text)) = snapshot.blob(SourceSide::Head, &repo_path)
        && let Ok(Some(kind)) = parse_spec_text(head_path, &text)
    {
        return Some(kind);
    }

    let old_path = snapshot
        .manifest
        .files
        .iter()
        .find(|f| f.new.as_ref().is_some_and(|s| s.path == repo_path))
        .and_then(|f| f.old.as_ref())
        .map(|s| &s.path)?;
    let (_, base_text) = snapshot.blob(SourceSide::DiffBase, old_path).ok()?;
    classify_spec_text(old_path.as_str(), &base_text)
}

/// Whether `(old_path, new_path)` should be compared with `oasdiff breaking`: `HEAD` is an
/// `OpenAPI` spec, or `HEAD` is neither `OpenAPI` nor `AsyncAPI` 3 while `DIFF_BASE` was an
/// `OpenAPI` spec.
pub(super) fn is_openapi_pair(
    snapshot: &LocalSnapshot,
    old_path: &RepoPath,
    new_path: &RepoPath,
) -> bool {
    if is_spec_extension(new_path.as_str()).is_none() {
        return false;
    }

    if let Ok((_, head_text)) = snapshot.blob(SourceSide::Head, new_path) {
        match parse_spec_text(new_path.as_str(), &head_text) {
            Ok(Some(SpecKind::OpenApi)) => return true,
            Ok(Some(SpecKind::AsyncApi3)) => return false,
            Ok(None) | Err(()) => {}
        }
    }

    snapshot
        .blob(SourceSide::DiffBase, old_path)
        .ok()
        .and_then(|(_, base_text)| classify_spec_text(old_path.as_str(), &base_text))
        == Some(SpecKind::OpenApi)
}

/// Normalizes `rel` resolved against `base_dir` (empty for the repository root); returns `None` if
/// `rel` is empty, absolute, contains backslashes, carries a URI/drive scheme, or climbs above the
/// repository root with `..`.
pub(super) fn repo_rel_from(base_dir: &str, rel: &str) -> Option<String> {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') || rel.contains("://") {
        return None;
    }

    if let Some((scheme, _)) = rel.split_once(':')
        && !scheme.contains('/')
        && (scheme.len() == 1
            || matches!(
                scheme.to_ascii_lowercase().as_str(),
                "http" | "https" | "file" | "ftp" | "data" | "javascript"
            ))
    {
        return None;
    }

    let mut parts: Vec<&str> = base_dir.split('/').filter(|p| !p.is_empty()).collect();
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Normalizes a repository-root-relative path (`./a/b` -> `a/b`).
pub(super) fn repo_rel(rel: &str) -> Option<String> {
    repo_rel_from("", rel)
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

/// Inspects `vacuum.conf.*` in `root`: returns `(in_repo_config_files, needs_isolation)`.
/// Isolation triggers when any Viper config or transitive local ruleset loads custom Go/JS
/// functions, enables HTTP/private network access, uses non-string or escaping paths, or sits in
/// an unparsed Viper config format.
pub(super) fn inspect_vacuum_config(root: &Path) -> (Vec<String>, bool) {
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
            if Path::new(&cfg)
                .extension()
                .and_then(|e| e.to_str())
                .is_none_or(|e| {
                    !matches!(
                        e.to_ascii_lowercase().as_str(),
                        "yaml" | "yml" | "json" | "toml"
                    )
                })
            {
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
            if inspect_vacuum_map(root, &map, &mut files, &mut visited_rulesets) {
                return (files.into_iter().collect(), true);
            }
        }
    }

    (files.into_iter().collect(), false)
}

fn inspect_vacuum_map(
    root: &Path,
    map: &serde_json::Map<String, Value>,
    files: &mut BTreeSet<String>,
    visited_rulesets: &mut BTreeSet<String>,
) -> bool {
    for (raw_key, val) in map {
        if val.is_null() {
            continue;
        }

        let key = raw_key.replace('_', "-").to_ascii_lowercase();
        match key.as_str() {
            "functions" | "functions-dir" | "functionsdir" | "output" => return true,
            "allow-http" | "allow-private-networks" | "fix" if val != &Value::Bool(false) => {
                return true;
            }
            "ruleset" => {
                let Some(s) = val.as_str() else {
                    return true;
                };
                if !is_builtin_ruleset(s) {
                    let Some(rel) = repo_rel(s) else {
                        return true;
                    };
                    if inspect_ruleset_file(root, &rel, files, visited_rulesets) {
                        return true;
                    }
                }
            }
            "ignore-file" | "base" | "ca-file" | "cert-file" | "key-file" | "changes"
            | "original" | "breaking-config" | "fix-file" | "fix-policy" => {
                let Some(s) = val.as_str() else {
                    return true;
                };
                let Some(rel) = repo_rel(s) else {
                    return true;
                };
                if root.join(&rel).is_file() {
                    files.insert(rel);
                }
            }
            _ => {}
        }
    }
    false
}

fn inspect_ruleset_file(
    root: &Path,
    rel: &str,
    files: &mut BTreeSet<String>,
    visited: &mut BTreeSet<String>,
) -> bool {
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
        return false;
    };
    let is_json = Path::new(rel)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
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
        for (raw_key, val) in &map {
            if val.is_null() {
                continue;
            }

            let key = raw_key.replace('_', "-").to_ascii_lowercase();
            if matches!(key.as_str(), "functions" | "functions-dir" | "functionsdir") {
                return true;
            }

            if key == "extends" {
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
            }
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
