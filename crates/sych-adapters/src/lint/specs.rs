//! Selection and configuration inspection for PostgreSQL migrations (`squawk`) and API
//! specifications (`vacuum`, `oasdiff`).

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use sych_core::db_schema::SqlDialect;
use sych_core::{RepoPath, SourceSide};

use crate::db_schema::sql_parse::infer_dialect_from_sql;
use crate::git::LocalSnapshot;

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

pub(super) fn parse_yaml<T: DeserializeOwned>(text: &str) -> Result<T, serde_saphyr::Error> {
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

/// Classifies `head_path` on `HEAD`; if `HEAD` broke the JSON/YAML syntax of an existing spec,
/// falls back to its `DIFF_BASE` counterpart so `vacuum` and `oasdiff` report `LINT_UNAVAILABLE`
/// instead of silently skipping the broken spec.
pub(super) fn spec_kind(snapshot: &LocalSnapshot, head_path: &str) -> Option<SpecKind> {
    is_spec_extension(head_path)?;
    let repo_path: RepoPath = head_path.parse().ok()?;
    if let Ok((_, text)) = snapshot.blob(SourceSide::Head, &repo_path)
        && let Ok(found) = parse_spec_text(head_path, &text)
    {
        return found;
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
/// `OpenAPI` spec, or `HEAD` failed to parse and `DIFF_BASE` was an `OpenAPI` spec.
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
            Ok(Some(SpecKind::AsyncApi3) | None) => return false,
            Err(()) => {}
        }
    }

    snapshot
        .blob(SourceSide::DiffBase, old_path)
        .ok()
        .and_then(|(_, base_text)| classify_spec_text(old_path.as_str(), &base_text))
        == Some(SpecKind::OpenApi)
}

#[derive(Deserialize, Default)]
#[serde(untagged)]
enum StringList {
    #[default]
    None,
    One(String),
    Many(Vec<String>),
}

impl StringList {
    fn into_vec(self) -> Vec<String> {
        match self {
            Self::None => Vec::new(),
            Self::One(s) => vec![s],
            Self::Many(v) => v,
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
struct VacuumConf {
    functions: Option<String>,
    ruleset: Option<String>,
    #[serde(default)]
    ignore_file: StringList,
    allow_http: Option<bool>,
    allow_private_networks: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct VacuumRuleset {
    functions: Option<IgnoredAny>,
    functions_dir: Option<String>,
}

/// Normalizes a relative repository path (`./a/b` -> `a/b`); returns `None` if it is empty,
/// absolute, a URL, or escapes the repository with `..`.
pub(super) fn repo_rel(rel: &str) -> Option<String> {
    if rel.starts_with('/') || rel.contains("://") {
        return None;
    }

    let mut parts: Vec<&str> = Vec::new();
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            other => parts.push(other),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Inspects `vacuum.conf.yaml` in `root`: returns `(in_repo_config_files, needs_isolation)`.
/// Isolation triggers when the config or its ruleset loads custom Go/JS functions, enables HTTP
/// network access, or references paths outside the repository.
pub(super) fn inspect_vacuum_config(root: &Path) -> (Vec<String>, bool) {
    let conf_path = root.join("vacuum.conf.yaml");
    if !conf_path.is_file() {
        return (Vec::new(), false);
    }

    let mut files = BTreeSet::from(["vacuum.conf.yaml".to_owned()]);
    let Ok(text) = fs::read_to_string(&conf_path) else {
        return (files.into_iter().collect(), false);
    };
    let Ok(conf) = parse_yaml::<VacuumConf>(&text) else {
        // Keep broken YAML un-isolated so `vacuum` reports the configuration error honestly.
        return (files.into_iter().collect(), false);
    };

    if conf.functions.is_some()
        || conf.allow_http == Some(true)
        || conf.allow_private_networks == Some(true)
    {
        return (files.into_iter().collect(), true);
    }

    if let Some(ruleset) = &conf.ruleset {
        let Some(rel) = repo_rel(ruleset) else {
            return (files.into_iter().collect(), true);
        };
        let ruleset_file = root.join(&rel);
        if let Ok(rs_text) = fs::read_to_string(&ruleset_file) {
            let is_json = Path::new(&rel)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
            let parsed = if is_json {
                serde_json::from_str::<VacuumRuleset>(&rs_text).ok()
            } else {
                parse_yaml::<VacuumRuleset>(&rs_text).ok()
            };
            if parsed.is_some_and(|rs| rs.functions.is_some() || rs.functions_dir.is_some()) {
                files.insert(rel);
                return (files.into_iter().collect(), true);
            }
        }

        if ruleset_file.is_file() {
            files.insert(rel);
        }
    }

    for ignore in conf.ignore_file.into_vec() {
        let Some(rel) = repo_rel(&ignore) else {
            return (files.into_iter().collect(), true);
        };
        if root.join(&rel).is_file() {
            files.insert(rel);
        }
    }

    (files.into_iter().collect(), false)
}
