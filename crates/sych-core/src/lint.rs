//! Diagnostics of pinned linters Sych runs itself on the head's changed files (ruff, oxlint,
//! arbitre, zizmor and others). Unlike imported CI reports they are derived from the pinned snapshot,
//! but they are still observations: the linter's rule set, and the project configuration it
//! read, decide what is reported.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use std::collections::BTreeSet;

use crate::publication::tr;
use crate::{
    BackendStatus, BindingKind, CiDiagnostic, Completeness, DiffManifest, Evidence,
    EvidenceBinding, EvidenceId, EvidenceKind, Finding, FindingCategory, FindingId, Lifecycle,
    Producer, ReviewLanguage, SchemaVersion, Severity, SourceSide, SourceSnapshot,
    SourceSnapshotId, Support, Timestamp, TrustClass, Validity, canonical_sha256, derived_uuid,
    glob_match, sha256,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LintFacts {
    pub schema_version: SchemaVersion,
    pub source_snapshot_id: SourceSnapshotId,
    pub side: SourceSide,
    /// Pinned linter name and version; `config_hash` covers the arguments Sych passed.
    pub producer: Producer,
    pub status: BackendStatus,
    /// Linted files of this side.
    pub files: Vec<String>,
    /// Project configuration files the linter may read; empty means its defaults.
    #[serde(default)]
    pub config: Vec<String>,
    /// Findings with a `CodeRef` when their line resolves on this side.
    pub diagnostics: Vec<CiDiagnostic>,
    /// Findings absent on the diff base at lines this diff does not change: a changed
    /// configuration, a moved file or a change elsewhere brought them. They enter the packet of
    /// their own file and of a changed configuration file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub introduced: Vec<CiDiagnostic>,
    #[serde(default)]
    pub limitations: Vec<String>,
}

impl LintFacts {
    pub fn evidence_id(&self) -> EvidenceId {
        let side = serde_json::to_value(self.side).unwrap_or_default();
        EvidenceId(derived_uuid(&[
            "lint",
            &self.producer.name,
            &self.source_snapshot_id.0.to_string(),
            side.as_str().unwrap_or_default(),
        ]))
    }

    /// Derived static evidence, partial: rules and configuration bound what it shows.
    pub fn to_evidence(
        &self,
        snapshot: &SourceSnapshot,
        observed_at: Timestamp,
    ) -> Result<Evidence, serde_json::Error> {
        let validity = match self.status {
            BackendStatus::Ready => Validity::Valid,
            BackendStatus::Unsupported => Validity::Unavailable,
            BackendStatus::Failed => Validity::Failed,
        };
        Ok(Evidence {
            schema_version: SchemaVersion,
            id: self.evidence_id(),
            kind: EvidenceKind::Static,
            source_snapshot_id: self.source_snapshot_id.clone(),
            producer: self.producer.clone(),
            binding: EvidenceBinding {
                kind: BindingKind::Source,
                head_oid: Some(snapshot.head.clone()),
                target_tip_oid: Some(snapshot.target_tip.clone()),
                tested_oid: None,
                environment_id: None,
            },
            validity,
            completeness: Completeness::Partial,
            trust_class: TrustClass::DerivedLocal,
            artifact_sha256: canonical_sha256(self)?,
            code_refs: self
                .diagnostics
                .iter()
                .chain(&self.introduced)
                .filter_map(|d| d.code_ref.clone())
                .collect(),
            limitations: self.limitations.clone(),
            observed_at,
        })
    }
}

/// A project review without models raises each located diagnostic of a ready linter as it
/// stands, but in generated files and `fixture_paths`; its rule and level are the linter's word.
pub fn findings(
    facts: &[LintFacts],
    manifest: &DiffManifest,
    fixture_paths: &[String],
    l: ReviewLanguage,
) -> Vec<Finding> {
    let generated: BTreeSet<&str> = manifest
        .files
        .iter()
        .filter(|f| f.generated)
        .filter_map(|f| f.new.as_ref().map(|s| s.path.as_str()))
        .collect();
    let skipped =
        |path: &str| generated.contains(path) || fixture_paths.iter().any(|g| glob_match(g, path));
    facts
        .iter()
        .filter(|f| f.status == BackendStatus::Ready)
        .flat_map(|f| {
            f.diagnostics
                .iter()
                .filter(|d| d.code_ref.is_some() && !skipped(&d.path))
                .map(move |d| finding(f, d, l))
        })
        .collect()
}

fn finding(facts: &LintFacts, d: &CiDiagnostic, l: ReviewLanguage) -> Finding {
    let tool = facts.producer.name.as_str();
    let code = d.code.as_deref().unwrap_or("-");
    let line = d.line.to_string();
    Finding {
        id: FindingId(derived_uuid(&[
            "finding", "lint", tool, &d.path, &line, code, &d.message,
        ])),
        category: FindingCategory::Improvement,
        // A linter's level is its own scale (sqruff calls layout an error), not a severity.
        severity: Severity::Low,
        support: Support::StaticTrace,
        title: format!("{tool} {code}"),
        explanation: d.message.clone(),
        triggering_conditions: Vec::new(),
        consequence: tr(
            l,
            "The pinned linter reports it under its rule; its documentation says what it costs.",
            "Закреплённый линтер сообщает об этом по своему правилу; что это стоит, сказано в его документации.",
        )
        .into(),
        anchors: d.code_ref.iter().cloned().collect(),
        evidence_ids: vec![facts.evidence_id()],
        rule_id: None,
        obligation_ids: Vec::new(),
        suggested_action: tr(
            l,
            "Fix it as the rule documents, or turn the rule off in the linter's configuration with a reason.",
            "Исправьте, как описано в правиле, или отключите правило в конфигурации линтера с объяснением.",
        )
        .into(),
        validation_expectation: tr(
            l,
            "The linter no longer reports it.",
            "Линтер больше об этом не сообщает.",
        )
        .into(),
        // Not the line: lineage follows the diagnostic while lines move.
        fingerprint: sha256(format!("lint\0{tool}\0{}\0{code}\0{}", d.path, d.message).as_bytes()),
        predecessor_finding_id: None,
        lifecycle: Lifecycle::Open,
        scope: d.path.clone(),
        limitations: Vec::new(),
        suggested_change: None,
        also: Vec::new(),
        proposed_by: Vec::new(),
        invariant: None,
        kept_check: None,
        revision_link: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ChangeStatus, CodeRef, ContentKind, FileChange, FileSide, GitHashAlgorithm, GitObjectId,
        RepoPath,
    };

    fn side(path: &str) -> FileSide {
        FileSide {
            path: path.parse::<RepoPath>().expect("path"),
            mode: "100644".into(),
            oid: GitObjectId::new(GitHashAlgorithm::Sha1, &"b".repeat(40)).expect("oid"),
            content: ContentKind::Text,
            line_count: Some(3),
        }
    }

    fn diagnostic(path: &str, located: bool) -> CiDiagnostic {
        let snapshot_id = SourceSnapshotId(sha256(b"s"));
        CiDiagnostic {
            code_ref: located.then(|| CodeRef {
                snapshot_id,
                side: SourceSide::Head,
                path: path.parse().expect("path"),
                blob_oid: GitObjectId::new(GitHashAlgorithm::Sha1, &"b".repeat(40)).expect("oid"),
                start_line: 2,
                end_line: 2,
                content_sha256: sha256(b"x"),
            }),
            path: path.into(),
            line: 2,
            level: "error".into(),
            code: Some("F401".into()),
            message: "`os` imported but unused".into(),
        }
    }

    #[test]
    fn located_diagnostics_outside_generated_and_fixture_files_become_low_findings() {
        let facts = LintFacts {
            schema_version: SchemaVersion,
            source_snapshot_id: SourceSnapshotId(sha256(b"s")),
            side: SourceSide::Head,
            producer: Producer {
                name: "ruff".into(),
                version: "1".into(),
                config_hash: None,
            },
            status: BackendStatus::Ready,
            files: Vec::new(),
            config: Vec::new(),
            diagnostics: vec![
                diagnostic("app/a.py", true),
                diagnostic("app/unlocated.py", false),
                diagnostic("app/gen.py", true),
                diagnostic("fixtures/x.py", true),
            ],
            introduced: Vec::new(),
            limitations: Vec::new(),
        };
        let manifest = DiffManifest {
            schema_version: SchemaVersion,
            method: String::new(),
            diff_base: GitObjectId::new(GitHashAlgorithm::Sha1, &"0".repeat(40)).expect("oid"),
            head: GitObjectId::new(GitHashAlgorithm::Sha1, &"1".repeat(40)).expect("oid"),
            files: vec![FileChange {
                status: ChangeStatus::Added,
                generated: true,
                generated_claim: false,
                old: None,
                new: Some(side("app/gen.py")),
                similarity: None,
                hunks: Vec::new(),
                limitations: Vec::new(),
            }],
            omissions: Vec::new(),
        };
        let out = findings(
            &[facts],
            &manifest,
            &["fixtures/**".into()],
            ReviewLanguage::En,
        );
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].title, "ruff F401");
        assert_eq!(out[0].severity, Severity::Low);
        assert_eq!(out[0].scope, "app/a.py");
    }
}
