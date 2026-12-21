//! Bounded deployment, permission and observability context retrieved from the pinned snapshot
//! and imported CI artifacts. Secret values and unrelated services are excluded; every artifact
//! carries its revision and every missing input is recorded explicitly.

mod settings;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use settings::{
    ArtifactRevision, ContextCategory, DeployContextSettings, MappingSource, ServiceMapping,
};

use crate::{
    BackendStatus, BindingKind, CodeRef, Completeness, Evidence, EvidenceBinding, EvidenceId,
    EvidenceKind, GitObjectId, Producer, RepoPath, SchemaVersion, SourceSnapshot, SourceSnapshotId,
    Timestamp, TrustClass, Validity, canonical_sha256, derived_uuid,
};

/// Allowlisted deployment structure; env values, Secret data and `ConfigMap` data are never stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeploymentSummary {
    pub kind: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_account: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
    /// Environment variable names only; values are never kept.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replicas: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
    #[serde(default)]
    pub has_readiness_probe: bool,
    #[serde(default)]
    pub templated: bool,
    pub path: RepoPath,
    pub revision: ArtifactRevision,
}

/// Allowlisted permission declaration summary (K8s RBAC, `NetworkPolicy`, Terraform/JSON IAM).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PermissionSummary {
    pub kind: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<String>,
    pub path: RepoPath,
    pub revision: ArtifactRevision,
}

/// One metric identifier removed or renamed in a changed diff hunk (`DIFF_BASE` -> `HEAD`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MetricChange {
    pub old_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_name: Option<String>,
    pub source_path: RepoPath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<CodeRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_ref: Option<CodeRef>,
}

/// One alert rule, dashboard panel or alarm contract referencing a removed or renamed metric.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AlertReference {
    pub metric_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renamed_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert_name: Option<String>,
    /// Source file whose metric change triggered this alert lookup.
    pub source_path: RepoPath,
    pub path: RepoPath,
    pub code_ref: CodeRef,
    pub revision_oid: GitObjectId,
    /// True when this alert file was also updated in the same change to reference `renamed_to`.
    pub updated_in_change: bool,
    pub format: String,
}

/// One bounded artifact slice attached for a matched service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttachedArtifact {
    pub category: ContextCategory,
    pub path: RepoPath,
    pub revision: ArtifactRevision,
    /// Exact anchorable span on `revision.side`; `None` for secret objects whose body is omitted
    /// or unrendered templates kept only as structural metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_ref: Option<CodeRef>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omitted_secrets: Vec<String>,
}

/// Status of one pinned #246 analyzer (`kubeconform`, `hadolint`, `shellcheck`, `arbitre`, `zizmor`)
/// reused across matched deployment and permission files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AnalyzerSummary {
    pub tool: String,
    pub status: BackendStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default)]
    pub validated_resources: u32,
    #[serde(default)]
    pub diagnostics_count: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limitations: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_id: Option<EvidenceId>,
}

/// Bounded deployment, permission and observability context for one mapped service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ServiceContext {
    pub name: String,
    pub mapping_source: MappingSource,
    pub matched_changed_paths: Vec<RepoPath>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manifests: Vec<AttachedArtifact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<AttachedArtifact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observability: Vec<AttachedArtifact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deployment_summaries: Vec<DeploymentSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permission_summaries: Vec<PermissionSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_context: Vec<String>,
}

impl ServiceContext {
    /// Whether this service covers `path`.
    #[must_use]
    pub fn touches(&self, path: &RepoPath) -> bool {
        self.matched_changed_paths.contains(path)
    }

    /// All attached artifacts across deployment manifests, permissions and observability.
    pub fn all_artifacts(&self) -> impl Iterator<Item = &AttachedArtifact> {
        self.manifests
            .iter()
            .chain(&self.permissions)
            .chain(&self.observability)
    }
}

/// Bounded deployment, permission and observability context facts for one change review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeployContextFacts {
    pub schema_version: SchemaVersion,
    pub source_snapshot_id: SourceSnapshotId,
    pub head_oid: GitObjectId,
    pub diff_base_oid: GitObjectId,
    pub target_tip_oid: GitObjectId,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<ServiceContext>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub metric_changes: Vec<MetricChange>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alert_references: Vec<AlertReference>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub analyzers: Vec<AnalyzerSummary>,
    /// Revision-bound summaries of imported `kubernetes_rendered` / `terraform_plan` CI artifacts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imported_infra: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmapped_packages: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limitations: Vec<String>,
}

impl DeployContextFacts {
    #[must_use]
    pub fn evidence_id(&self) -> EvidenceId {
        EvidenceId(derived_uuid(&[
            "deploy_context",
            &self.source_snapshot_id.0.to_string(),
        ]))
    }

    /// First 12 hex characters of a commit or blob OID for compact revision display.
    #[must_use]
    pub fn short_oid(oid: &GitObjectId) -> &str {
        let hex = oid.hex();
        let end = hex.len().min(12);
        &hex[..end]
    }

    /// Derived infrastructure evidence pinned to the snapshot's `HEAD` and `TARGET_TIP`.
    pub fn to_evidence(
        &self,
        snapshot: &SourceSnapshot,
        observed_at: Timestamp,
    ) -> Result<Evidence, serde_json::Error> {
        let mut code_refs = Vec::new();
        for r in self
            .alert_references
            .iter()
            .map(|a| &a.code_ref)
            .chain(
                self.services
                    .iter()
                    .flat_map(ServiceContext::all_artifacts)
                    .filter_map(|a| a.code_ref.as_ref()),
            )
            .chain(
                self.metric_changes
                    .iter()
                    .flat_map(|m| m.base_ref.iter().chain(&m.head_ref)),
            )
        {
            if !code_refs.contains(r) {
                code_refs.push(r.clone());
            }
        }

        let mut limitations = self.limitations.clone();
        for l in self
            .services
            .iter()
            .flat_map(|s| &s.missing_context)
            .chain(self.analyzers.iter().flat_map(|a| &a.limitations))
        {
            if !limitations.contains(l) {
                limitations.push(l.clone());
            }
        }

        let completeness = if code_refs.is_empty() && self.imported_infra.is_empty() {
            Completeness::Unknown
        } else {
            Completeness::Partial
        };

        Ok(Evidence {
            schema_version: SchemaVersion,
            id: self.evidence_id(),
            kind: EvidenceKind::Infrastructure,
            source_snapshot_id: self.source_snapshot_id.clone(),
            producer: Producer {
                name: "sych-deploy-context".into(),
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
            completeness,
            trust_class: TrustClass::DerivedLocal,
            artifact_sha256: canonical_sha256(self)?,
            code_refs,
            limitations,
            observed_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ComparisonMode, GitHashAlgorithm, SnapshotHeadKind, sha256};

    #[test]
    fn deploy_context_evidence_binds_head_and_target_tip_and_collects_limitations() {
        let oid = |c: char| {
            GitObjectId::new(GitHashAlgorithm::Sha1, &c.to_string().repeat(40)).expect("oid")
        };
        let snap_id = SourceSnapshotId(sha256(b"snap"));
        let snapshot = SourceSnapshot {
            schema_version: SchemaVersion,
            id: snap_id.clone(),
            repository: "local:test".into(),
            target_ref: Some("main".into()),
            target_tip: oid('a'),
            diff_base: oid('b'),
            head: oid('c'),
            head_ref: Some("feat".into()),
            head_kind: SnapshotHeadKind::Committed,
            comparison: ComparisonMode::MergeBase,
            project: None,
            source_manifest_hash: sha256(b"src"),
            diff_manifest_hash: sha256(b"diff"),
            created_at: Timestamp::now(),
        };
        let facts = DeployContextFacts {
            schema_version: SchemaVersion,
            source_snapshot_id: snap_id,
            head_oid: oid('c'),
            diff_base_oid: oid('b'),
            target_tip_oid: oid('a'),
            services: Vec::new(),
            metric_changes: Vec::new(),
            alert_references: Vec::new(),
            analyzers: Vec::new(),
            imported_infra: Vec::new(),
            unmapped_packages: vec!["services/orders".into()],
            limitations: vec!["DEPLOY_CONTEXT_UNMAPPED: services/orders".into()],
        };
        let ev = facts
            .to_evidence(&snapshot, Timestamp::now())
            .expect("evidence");
        assert_eq!(ev.kind, EvidenceKind::Infrastructure);
        assert_eq!(ev.binding.head_oid, Some(oid('c')));
        assert_eq!(ev.binding.target_tip_oid, Some(oid('a')));
        assert_eq!(ev.completeness, Completeness::Unknown);
        assert_eq!(ev.limitations, ["DEPLOY_CONTEXT_UNMAPPED: services/orders"]);
    }
}
