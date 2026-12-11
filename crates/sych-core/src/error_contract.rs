//! Bounded error-handling contract facts: enclosing functions, base-revision docs and callers,
//! kept strictly separate from pinned lint status and imported CI status.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    BackendStatus, BindingKind, CiFormat, CodeRef, Completeness, Evidence, EvidenceBinding,
    EvidenceId, EvidenceKind, Language, Producer, RepoPath, SchemaVersion, SourceSnapshot,
    SourceSnapshotId, SyntaxKind, Timestamp, TrustClass, Validity, canonical_sha256, derived_uuid,
};

/// Repository settings under `error_contracts` in `.sych/config.yaml`.
/// Read strictly from the target tip so a change cannot disable its own contract review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ErrorContractSettings {
    pub enabled: bool,
    /// Maximum triggered functions inspected per review run.
    pub max_functions: u32,
    /// Maximum caller spans attached per triggered function.
    pub max_callers_per_function: u32,
    /// Maximum lines for an enclosing function span on either side.
    pub max_function_lines: u32,
    /// Maximum lines for a doc comment or docstring span on either side.
    pub max_doc_lines: u32,
}

impl ErrorContractSettings {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Default for ErrorContractSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_functions: 8,
            max_callers_per_function: 4,
            max_function_lines: 160,
            max_doc_lines: 60,
        }
    }
}

/// Separate status of one pinned linter touching the triggered files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LintChannelStatus {
    pub linter: String,
    pub status: BackendStatus,
    pub changed_line_diagnostics: u32,
    pub total_diagnostics: u32,
    pub summary: String,
}

/// Separate status of one imported CI report; green CI proves executed paths passed,
/// not that error-handling contracts are tested.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CiChannelStatus {
    pub report: String,
    pub format: CiFormat,
    pub head_bound: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_success: Option<bool>,
    pub tests_passed: u32,
    pub tests_failed: u32,
    pub tests_errored: u32,
    pub tests_skipped: u32,
    pub diagnostics: u32,
    pub summary: String,
}

/// How callers of a triggered function were resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CallerSource {
    Lsp,
    TextSearchFallback,
}

/// A function's doc comment or docstring span on one revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DocContract {
    pub code_ref: CodeRef,
    /// Hint whether the doc text names errors, exceptions, throws or panics.
    pub mentions_errors: bool,
}

/// One changed AST error-handling or fallback trigger inside a function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ErrorTrigger {
    pub kind: SyntaxKind,
    pub code_ref: CodeRef,
    pub detail: String,
}

/// Bounded contract evidence collected for one modified function with an error-handling change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ErrorContractCase {
    pub path: RepoPath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_path: Option<RepoPath>,
    pub language: Language,
    pub symbol: String,
    pub triggers: Vec<ErrorTrigger>,
    /// Propagation cues present on `DIFF_BASE` and missing or reduced on `HEAD`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub base_propagation_removed: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_function: Option<CodeRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_function: Option<CodeRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_docs: Option<DocContract>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_docs: Option<DocContract>,
    pub docs_changed: bool,
    pub caller_source: CallerSource,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callers: Vec<CodeRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caller_tests: Vec<CodeRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limitations: Vec<String>,
    /// Concrete error-path test needed to verify or witness this function's error contract.
    pub suggested_error_test: String,
}

/// Separate lint status, CI status and bounded error-handling contract evidence for one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ErrorContractFacts {
    pub schema_version: SchemaVersion,
    pub source_snapshot_id: SourceSnapshotId,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lint_status: Vec<LintChannelStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ci_status: Vec<CiChannelStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cases: Vec<ErrorContractCase>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub truncated_functions: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limitations: Vec<String>,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's `skip_serializing_if` passes a reference
const fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl ErrorContractCase {
    /// Whether this case touches `path` on either the head or base side.
    #[must_use]
    pub fn touches(&self, path: &RepoPath) -> bool {
        &self.path == path || self.base_path.as_ref() == Some(path)
    }

    /// All source spans attached to this case.
    pub fn code_refs(&self) -> impl Iterator<Item = &CodeRef> {
        self.base_function
            .iter()
            .chain(&self.head_function)
            .chain(self.base_docs.iter().map(|d| &d.code_ref))
            .chain(self.head_docs.iter().map(|d| &d.code_ref))
            .chain(self.triggers.iter().map(|t| &t.code_ref))
            .chain(&self.callers)
            .chain(&self.caller_tests)
    }
}

impl ErrorContractFacts {
    #[must_use]
    pub fn evidence_id(&self) -> EvidenceId {
        EvidenceId(derived_uuid(&[
            "error_contract",
            &self.source_snapshot_id.0.to_string(),
        ]))
    }

    /// Derived contract evidence (`EvidenceKind::Contract`), kept separate from lint (`Static`)
    /// and CI (`Test`/`Static`) evidence records.
    pub fn to_evidence(
        &self,
        snapshot: &SourceSnapshot,
        observed_at: Timestamp,
    ) -> Result<Evidence, serde_json::Error> {
        let mut code_refs = Vec::new();
        for r in self.cases.iter().flat_map(ErrorContractCase::code_refs) {
            if !code_refs.contains(r) {
                code_refs.push(r.clone());
            }
        }
        let mut limitations = self.limitations.clone();
        for l in self.cases.iter().flat_map(|c| &c.limitations) {
            if !limitations.contains(l) {
                limitations.push(l.clone());
            }
        }
        Ok(Evidence {
            schema_version: SchemaVersion,
            id: self.evidence_id(),
            kind: EvidenceKind::Contract,
            source_snapshot_id: self.source_snapshot_id.clone(),
            producer: Producer {
                name: "sych-error-contract".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                config_hash: None,
            },
            binding: EvidenceBinding {
                kind: BindingKind::Source,
                head_oid: Some(snapshot.head.clone()),
                target_tip_oid: Some(snapshot.target_tip.clone()),
                tested_oid: None,
                environment_id: None,
            },
            validity: Validity::Valid,
            completeness: Completeness::Partial,
            trust_class: TrustClass::DerivedLocal,
            artifact_sha256: canonical_sha256(self)?,
            code_refs,
            limitations,
            observed_at,
        })
    }

    /// Deterministic error-path tests for cases touching `paths` (or all cases if `paths` is empty).
    #[must_use]
    pub fn suggested_tests(&self, paths: &[RepoPath]) -> Vec<String> {
        let mut out = Vec::new();
        for case in &self.cases {
            if !paths.is_empty() && !paths.iter().any(|p| case.touches(p)) {
                continue;
            }

            if !out.contains(&case.suggested_error_test) {
                out.push(case.suggested_error_test.clone());
            }
        }
        out
    }
}

/// Deterministic, concrete error-path test recommendation naming the function, file, trigger
/// and expected negative assertion form for the language.
#[must_use]
pub fn default_error_path_test(
    language: Language,
    path: &RepoPath,
    symbol: &str,
    trigger_detail: &str,
) -> String {
    let cue = trigger_detail.trim();
    match language {
        Language::Python => format!(
            "Add an error-path test for `{symbol}` in `{path}` injecting the failing input/dependency \
             handled by `{cue}` and asserting the documented exception propagates (e.g. `pytest.raises(...)`) \
             or asserting the updated fallback contract if intentional."
        ),
        Language::Rust => format!(
            "Add an error-path unit test for `{symbol}` in `{path}` triggering the error branch at `{cue}` \
             and asserting `Err(...)` propagation (or the updated documented fallback) rather than only the happy path."
        ),
        Language::Typescript => format!(
            "Add an error-path test for `{symbol}` in `{path}` triggering the failure caught by `{cue}` \
             and asserting `expect(...).rejects.toThrow(...)` / `expect(() => ...).toThrow(...)` \
             (or the updated documented fallback) rather than only the happy path."
        ),
        Language::Go => format!(
            "Add an error-path test for `{symbol}` in `{path}` triggering the failure at `{cue}` \
             and asserting a non-nil error return (or the updated documented fallback)."
        ),
    }
}

/// Whether documentation text mentions error, exception, throw or panic contracts.
#[must_use]
pub fn doc_mentions_errors(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "error",
        "err(",
        "raises",
        "raise ",
        "exception",
        "@throws",
        "throws",
        "throw ",
        "rejects",
        "panic",
        "fail",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_default_matches_expected_bounds() {
        let s = ErrorContractSettings::default();
        assert!(s.is_default());
        assert!(s.enabled);
        assert_eq!(s.max_functions, 8);
        assert_eq!(s.max_callers_per_function, 4);
        assert_eq!(s.max_function_lines, 160);
        assert_eq!(s.max_doc_lines, 60);
    }

    #[test]
    fn default_error_path_test_names_symbol_path_and_language_assertion() {
        let py = default_error_path_test(
            Language::Python,
            &"src/parse.py".parse().expect("path"),
            "parse_item",
            "except ValueError:",
        );
        assert!(
            py.contains("parse_item")
                && py.contains("src/parse.py")
                && py.contains("pytest.raises")
        );

        let rs = default_error_path_test(
            Language::Rust,
            &"src/config.rs".parse().expect("path"),
            "parse_config",
            ".unwrap_or_default()",
        );
        assert!(rs.contains("parse_config") && rs.contains("Err(...)"));

        let ts = default_error_path_test(
            Language::Typescript,
            &"src/orders.ts".parse().expect("path"),
            "loadOrder",
            "catch (err)",
        );
        assert!(ts.contains("loadOrder") && ts.contains("toThrow"));
    }
}
