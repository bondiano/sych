//! Import of CI reports into normalized `CiFacts`. Reports are
//! data from outside the snapshot: they are parsed, never executed, and their spans are
//! mapped onto the head only when the manifest says the head is what was tested.

pub mod archive;
mod cargo;
mod coverage;
mod db_schema;
mod findings;
pub(crate) use findings::sarif;
mod golang;
mod junit;
mod kubernetes;
pub mod normalize;
mod outcomes;
mod runtime_obs;
mod terraform;

use std::fmt::Display;
use std::path::Path;

use sych_core::{
    CiFacts, CiFormat, CiManifest, CiOrigin, Redactor, RepoPath, STALE, SourceSide, TestStatus,
    UNBOUND,
};
use thiserror::Error;

use crate::git::LocalSnapshot;

#[derive(Debug, Error)]
pub enum CiError {
    #[error("{0}: neither cargo --message-format=json nor JUnit XML")]
    UnknownFormat(String),
    #[error("{report}: invalid JUnit XML: {source}")]
    Junit {
        report: String,
        #[source]
        source: quick_xml::Error,
    },
    #[error("{report}: malformed report: {detail}")]
    Malformed { report: String, detail: String },
}

/// Diagnostics and tests kept per report; the rest is named in limitations.
const MAX_RECORDS: usize = 2000;
/// XML nesting a report may use; deeper input is refused, not walked.
const MAX_DEPTH: usize = 64;

fn malformed(facts: &CiFacts, detail: &dyn Display) -> CiError {
    CiError::Malformed {
        report: facts.report.clone(),
        detail: detail.to_string(),
    }
}

fn detect(text: &str) -> Option<CiFormat> {
    let start = text.trim_start();
    let first = start.lines().next().unwrap_or_default();
    if first.starts_with("mode: ") {
        return Some(CiFormat::GoCover);
    }

    if first.starts_with("{\"Time\":") || first.starts_with("{\"Action\":") {
        return Some(CiFormat::GoTestJson);
    }

    if start.starts_with('{')
        && let Some(kind) = detect_sych_json(text)
    {
        return Some(kind);
    }

    if (first.starts_with("# ") || start.starts_with('{')) && start.contains("\"posn\"") {
        return Some(CiFormat::GoVetJson);
    }

    if start.starts_with('<') {
        Some(if start.contains("<coverage") {
            CiFormat::Cobertura
        } else {
            CiFormat::Junit
        })
    } else if (start.starts_with("---")
        || start.starts_with("apiVersion:")
        || start.starts_with("kind:"))
        && start.contains("apiVersion:")
    {
        Some(CiFormat::KubernetesRendered)
    } else if start.starts_with("TN:") || start.starts_with("SF:") {
        Some(CiFormat::Lcov)
    } else if start.starts_with('[') {
        Some(CiFormat::GitlabCodeQuality)
    } else if start.starts_with('{')
        && start.contains("\"format_version\"")
        && start.contains("\"terraform_version\"")
    {
        Some(CiFormat::TerraformPlan)
    } else if start.starts_with('{') && start.contains("\"runs\"") {
        Some(CiFormat::Sarif)
    } else if start
        .lines()
        .next()
        .and_then(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .is_some_and(|v| v.get("reason").is_some())
    {
        Some(CiFormat::CargoJson)
    } else {
        None
    }
}

/// Disambiguates Sych's own JSON CI artifacts by top-level object keys rather
/// than bare substring checks (avoiding false matches when a command name or
/// table name contains another format's keyword).
fn detect_sych_json(text: &str) -> Option<CiFormat> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let obj = value.as_object()?;
    if obj.get("commands").is_some_and(serde_json::Value::is_array) {
        return Some(CiFormat::SychManifest);
    }

    if obj
        .get("observations")
        .is_some_and(serde_json::Value::is_array)
        && obj.contains_key("schema_version")
    {
        return Some(CiFormat::RuntimeObservation);
    }

    if obj.get("dialect").is_some_and(serde_json::Value::is_string)
        && obj.get("schemas").is_some_and(serde_json::Value::is_array)
    {
        return Some(CiFormat::DbSchemaSnapshot);
    }

    if obj.get("tables").is_some_and(serde_json::Value::is_array)
        && (obj.contains_key("schema_version") || obj.contains_key("version"))
        && !obj.contains_key("runs")
    {
        return Some(CiFormat::DbModelManifest);
    }

    None
}

/// Normalizes one locally given report, its format detected from content.
pub fn import(
    snapshot: &LocalSnapshot,
    name: &str,
    text: &str,
    manifest: Option<&CiManifest>,
) -> Result<CiFacts, CiError> {
    import_as(snapshot, name, text, manifest, None, None)
}

/// Optional side and redaction context for [`import_with_options`].
pub(crate) struct ImportOptions<'a> {
    pub(crate) manifest: Option<&'a CiManifest>,
    pub(crate) format: Option<CiFormat>,
    pub(crate) origin: Option<CiOrigin>,
    pub(crate) side: Option<SourceSide>,
    pub(crate) redactor: &'a Redactor,
}

/// Normalizes one report. `name` is the file name shown in the result; `format` is the declared
/// format of an expected report (detected when `None`); `origin` binds an authenticated one.
pub fn import_as(
    snapshot: &LocalSnapshot,
    name: &str,
    text: &str,
    manifest: Option<&CiManifest>,
    format: Option<CiFormat>,
    origin: Option<CiOrigin>,
) -> Result<CiFacts, CiError> {
    import_with_options(
        snapshot,
        name,
        text,
        ImportOptions {
            manifest,
            format,
            origin,
            side: None,
            redactor: Redactor::builtin(),
        },
    )
}

/// Normalizes one report with an optional explicit [`SourceSide`] binding and custom [`Redactor`].
pub(crate) fn import_with_options(
    snapshot: &LocalSnapshot,
    name: &str,
    text: &str,
    opts: ImportOptions<'_>,
) -> Result<CiFacts, CiError> {
    let format = opts
        .format
        .or_else(|| detect(text))
        .ok_or_else(|| CiError::UnknownFormat(name.to_owned()))?;
    let report = Path::new(name)
        .file_name()
        .map_or_else(|| name.to_owned(), |n| n.to_string_lossy().into_owned());
    let mut facts = CiFacts::new(snapshot.snapshot.id.clone(), format, report);
    facts.manifest = opts.manifest.cloned();
    facts.side = opts.side;
    match format {
        CiFormat::CargoJson => cargo::parse(text, &mut facts),
        CiFormat::Junit => junit::parse(text, &mut facts)?,
        CiFormat::Sarif => findings::sarif(text, &mut facts)?,
        CiFormat::GitlabCodeQuality => findings::code_quality(text, &mut facts)?,
        CiFormat::Lcov => coverage::lcov(text, &mut facts)?,
        CiFormat::Cobertura => coverage::cobertura(text, &mut facts)?,
        CiFormat::SychManifest => {
            outcomes::parse(text, &snapshot.snapshot, &mut facts, opts.redactor)?;
        }
        CiFormat::GoTestJson => golang::test_json(text, &mut facts)?,
        CiFormat::GoCover => golang::cover(text, root_module(snapshot).as_deref(), &mut facts)?,
        CiFormat::GoVetJson => golang::vet_json(text, &mut facts)?,
        CiFormat::TerraformPlan => terraform::parse(text, &mut facts)?,
        CiFormat::KubernetesRendered => kubernetes::parse(text, &mut facts)?,
        CiFormat::DbSchemaSnapshot => db_schema::parse_snapshot(text, &mut facts)?,
        CiFormat::DbModelManifest => db_schema::parse_manifest(text, &mut facts)?,
        CiFormat::RuntimeObservation => {
            runtime_obs::parse(text, &snapshot.snapshot, &mut facts, opts.redactor)?;
        }
    }
    facts.origin = opts.origin;
    if facts.manifest.is_none() && facts.origin.is_none() {
        facts.limitations.push(format!(
            "{UNBOUND}: no CI manifest, so toolchain, features, target and tested commit are unknown"
        ));
    }

    tracing::info!(report = %facts.report, format = ?format, side = ?opts.side, bound = facts.bound_to(&snapshot.snapshot), diagnostics = facts.diagnostics.len(), tests = facts.tests.len(), "CI report imported");
    if facts.bound_to(&snapshot.snapshot) {
        for d in &mut facts.diagnostics {
            d.code_ref = repo_suffixes(&d.path)
                .find_map(|p| snapshot.code_ref(SourceSide::Head, &p, d.line, d.line).ok());
        }
    } else if opts.side == Some(SourceSide::DiffBase) {
        facts.limitations.push(
            "DIFF_BASE: the report observed diff_base rather than head; it cannot satisfy a \
             head-bound check"
                .into(),
        );
    } else if facts.manifest.is_some() || facts.origin.is_some() {
        facts.limitations.push(format!(
            "{STALE}: the report tested another commit or an unproven checkout; its locations \
             are not mapped onto the head"
        ));
    }

    // A test changed in the reviewed diff is not an independent oracle for that diff.
    let changed: Vec<&str> = snapshot
        .manifest
        .files
        .iter()
        .filter_map(|f| f.new.as_ref())
        .map(|side| side.path.as_str())
        .collect();
    let mut changed_tests: Vec<&str> = facts
        .tests
        .iter()
        .filter_map(|t| t.file.as_deref())
        .filter(|f| changed.contains(f))
        .collect();
    changed_tests.sort_unstable();
    changed_tests.dedup();
    if !changed_tests.is_empty() {
        let list = changed_tests.join(", ");
        facts.limitations.push(format!(
            "TEST_CHANGED: {list} changed in the reviewed diff; its outcome is not an independent oracle"
        ));
    }

    let skipped = facts
        .tests
        .iter()
        .filter(|t| t.status == TestStatus::Skipped)
        .count();
    if skipped > 0 {
        facts
            .limitations
            .push(format!("{skipped} tests skipped: not run, so not evidence"));
    }

    Ok(facts)
}

/// `path` and, for an absolute CI checkout path, its suffixes from the longest down: Go race
/// and vet reports name `/ci/src/repo/pkg/file.go`.
fn repo_suffixes(path: &str) -> impl Iterator<Item = RepoPath> + '_ {
    let parts: Vec<&str> = path.split('/').collect();
    (0..parts.len().min(16))
        .filter(move |&i| i == 0 || path.starts_with('/'))
        .filter_map(move |i| parts[i..].join("/").parse().ok())
}

/// The `module` of the head's root `go.mod`, which Go coverage paths start with.
fn root_module(snapshot: &LocalSnapshot) -> Option<String> {
    let (_, text) = snapshot
        .blob(SourceSide::Head, &"go.mod".parse().ok()?)
        .ok()?;
    text.lines()
        .find_map(|l| l.trim().strip_prefix("module "))
        .map(|m| m.trim().trim_matches('"').to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_are_detected_by_content() {
        assert_eq!(
            detect("<?xml version=\"1.0\"?><testsuites/>"),
            Some(CiFormat::Junit)
        );
        assert_eq!(
            detect("{\"reason\":\"build-finished\",\"success\":true}\n"),
            Some(CiFormat::CargoJson)
        );
        assert_eq!(detect("PASS src/a.test.ts"), None);
        assert_eq!(detect("TN:\nSF:src/a.rs\n"), Some(CiFormat::Lcov));
        assert_eq!(
            detect("<?xml version=\"1.0\"?><coverage/>"),
            Some(CiFormat::Cobertura)
        );
        assert_eq!(
            detect("{\"version\":\"2.1.0\",\"runs\":[]}"),
            Some(CiFormat::Sarif)
        );
        assert_eq!(
            detect("[{\"check_name\":\"x\"}]"),
            Some(CiFormat::GitlabCodeQuality)
        );
        assert_eq!(detect("mode: atomic\n"), Some(CiFormat::GoCover));
        assert_eq!(
            detect("{\"format_version\":\"1.2\",\"terraform_version\":\"1.9.5\"}"),
            Some(CiFormat::TerraformPlan)
        );
        assert_eq!(
            detect("---\napiVersion: apps/v1\nkind: Deployment\n"),
            Some(CiFormat::KubernetesRendered)
        );
        assert_eq!(
            detect("{\"Time\":\"2026-01-01T00:00:00Z\",\"Action\":\"start\"}\n"),
            Some(CiFormat::GoTestJson)
        );
        assert_eq!(
            detect("# ex/orders\n{\"ex/orders\": {\"printf\": [{\"posn\": \"/a.go:1:1\"}]}}"),
            Some(CiFormat::GoVetJson)
        );
    }

    #[test]
    fn absolute_ci_paths_are_tried_by_suffix() {
        let found: Vec<String> = repo_suffixes("/ci/src/orders/create.go")
            .map(|p| p.to_string())
            .collect();
        assert!(found.contains(&"orders/create.go".to_owned()), "{found:?}");
        assert_eq!(repo_suffixes("orders/create.go").count(), 1);
    }
}
