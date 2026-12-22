//! Repository configuration and revision metadata types for bounded deployment and
//! observability context retrieval.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::config::Problems;
use crate::{GitObjectId, SourceSide};

/// Explicit package-to-service mapping declared in trusted target-tip `.sych/config.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceMapping {
    pub name: String,
    /// Globs of source or package paths belonging to this service.
    pub packages: Vec<String>,
    /// Optional explicit globs of deployment manifests (K8s, Helm, Dockerfile, Terraform).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manifests: Vec<String>,
    /// Optional explicit globs of permission declarations (RBAC, `NetworkPolicy`, IAM).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<String>,
    /// Optional explicit globs of metric, alert, dashboard or SLO contracts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observability: Vec<String>,
}

/// Repository settings under `deploy_context` in `.sych/config.yaml`.
/// Read strictly from the target tip so a PR cannot hide service mappings or widen bounds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DeployContextSettings {
    pub enabled: bool,
    /// Reuse pinned #246 analyzers (`kubeconform`, `hadolint`, `shellcheck`) on attached
    /// deployment and permission files when `--semantic on`.
    pub run_analyzers: bool,
    /// Maximum services attached per review run.
    pub max_services: u32,
    /// Maximum deployment, permission or observability files inspected per service.
    pub max_files_per_service: u32,
    /// Maximum spans attached per context category per service.
    pub max_spans_per_category: u32,
    /// Maximum lines per attached deployment, permission or alert span.
    pub max_span_lines: u32,
    /// Maximum removed or renamed metric literals searched across observability contracts.
    pub max_metric_queries: u32,
    /// Optional explicit monorepo package-to-service mappings (highest precedence).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<ServiceMapping>,
}

impl DeployContextSettings {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub(crate) fn validate(&self, p: &mut Problems<'_>) {
        for (key, value) in [
            ("max_services", self.max_services),
            ("max_files_per_service", self.max_files_per_service),
            ("max_spans_per_category", self.max_spans_per_category),
            ("max_span_lines", self.max_span_lines),
            ("max_metric_queries", self.max_metric_queries),
        ] {
            p.check(
                value > 0,
                format!("deploy_context.{key}"),
                "must be at least 1",
            );
        }

        let mut seen = BTreeSet::new();
        for (i, svc) in self.services.iter().enumerate() {
            let trimmed = svc.name.trim();
            p.check(
                !trimmed.is_empty(),
                format!("deploy_context.services[{i}].name"),
                "service name must not be empty",
            );
            if !trimmed.is_empty() && !seen.insert(trimmed.to_ascii_lowercase()) {
                p.push(
                    format!("deploy_context.services[{i}].name"),
                    &format!("duplicate service mapping `{trimmed}`"),
                );
            }

            p.check(
                !svc.packages.is_empty() && svc.packages.iter().all(|g| !g.trim().is_empty()),
                format!("deploy_context.services[{i}].packages"),
                "needs at least one non-empty path glob",
            );
            for (field, globs) in [
                ("manifests", &svc.manifests),
                ("permissions", &svc.permissions),
                ("observability", &svc.observability),
            ] {
                p.check(
                    globs.iter().all(|g| !g.trim().is_empty()),
                    format!("deploy_context.services[{i}].{field}"),
                    "globs must not be empty",
                );
            }
        }
    }
}

impl Default for DeployContextSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            run_analyzers: true,
            max_services: 4,
            max_files_per_service: 8,
            max_spans_per_category: 6,
            max_span_lines: 80,
            max_metric_queries: 16,
            services: Vec::new(),
        }
    }
}

/// How a changed package or file was mapped to a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MappingSource {
    ExplicitPolicy,
    PackageManifest,
    WorkspaceDependency,
    DirectoryConvention,
    MetricContractLookup,
}

/// Kind of retrieved deployment or observability artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContextCategory {
    DeploymentManifest,
    PermissionDeclaration,
    ObservabilityContract,
}

/// Exact Git revision and blob identity behind one retrieved artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactRevision {
    pub side: SourceSide,
    pub commit_oid: GitObjectId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_oid: Option<GitObjectId>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_yaml;

    #[test]
    fn settings_defaults_are_valid_and_identified_as_default() {
        let s = DeployContextSettings::default();
        assert!(s.is_default());
        assert!(s.enabled);
        assert!(s.run_analyzers);
        let mut problems = Problems::new(".sych/config.yaml");
        s.validate(&mut problems);
        assert!(problems.errors.is_empty(), "{:?}", problems.errors);
    }

    #[test]
    fn settings_validation_rejects_zero_bounds_and_duplicate_or_empty_services() {
        let yaml = r#"
enabled: true
max_services: 0
max_metric_queries: 0
services:
  - name: "orders"
    packages: ["services/orders/**"]
  - name: "ORDERS"
    packages: []
  - name: " "
    packages: [" "]
    alerts_extra: []
"#;
        assert!(parse_yaml::<DeployContextSettings>(".sych/config.yaml", yaml).is_err());

        let valid_yaml = r#"
enabled: true
max_services: 0
max_metric_queries: 0
services:
  - name: "orders"
    packages: ["services/orders/**"]
  - name: "ORDERS"
    packages: []
  - name: " "
    packages: [" "]
"#;
        let parsed: DeployContextSettings =
            parse_yaml(".sych/config.yaml", valid_yaml).expect("parses");
        assert!(!parsed.is_default());
        let mut problems = Problems::new(".sych/config.yaml");
        parsed.validate(&mut problems);
        let paths: Vec<&str> = problems.errors.iter().map(|e| e.path.as_str()).collect();
        assert!(paths.contains(&"deploy_context.max_services"), "{paths:?}");
        assert!(
            paths.contains(&"deploy_context.max_metric_queries"),
            "{paths:?}"
        );
        assert!(
            paths.contains(&"deploy_context.services[1].name"),
            "{paths:?}"
        );
        assert!(
            paths.contains(&"deploy_context.services[1].packages"),
            "{paths:?}"
        );
        assert!(
            paths.contains(&"deploy_context.services[2].name"),
            "{paths:?}"
        );
    }
}
