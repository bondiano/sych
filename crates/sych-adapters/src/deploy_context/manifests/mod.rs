//! Deployment manifest and permission declaration extraction with per-document YAML slicing,
//! K8s RBAC/`NetworkPolicy` traversal, Terraform/IAM block extraction, Dockerfile parsing, and
//! strict secret hygiene (Secret bodies, `ConfigMap` data, `.tfvars` and literal `env[].value`
//! lines never reach model input).

mod dockerfile;
mod k8s_collect;
mod k8s_index;
mod terraform;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;
use sych_core::deploy_context::{
    AttachedArtifact, DeployContextFacts, DeploymentSummary, PermissionSummary,
};
use sych_core::{GitObjectId, RepoPath, glob_match, is_secret_path};

pub(crate) use k8s_index::index_k8s;
pub(crate) use terraform::parse_tf_blocks;

use super::RetrievalBounds;
use super::mapping::{ResolvedService, path_in_dir};
use crate::git::LocalSnapshot;

/// Paths whose body is denied for deployment context retrieval even beyond `is_secret_path`.
pub(crate) fn is_denied_secret_infra_path(path: &str) -> bool {
    if is_secret_path(path) {
        return true;
    }

    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    name.ends_with(".tfvars")
        || name.ends_with(".tfvars.json")
        || name.contains(".sops.")
        || name.contains(".enc.")
        || matches!(
            name,
            "secret.yaml"
                | "secret.yml"
                | "secret.json"
                | "secrets.yaml"
                | "secrets.yml"
                | "secrets.json"
        )
        || name.ends_with("-secret.yaml")
        || name.ends_with("-secret.yml")
        || name.ends_with("-secret.json")
        || name.ends_with("-secrets.yaml")
        || name.ends_with("-secrets.yml")
        || name.ends_with("-secrets.json")
        || name.ends_with("_secret.yaml")
        || name.ends_with("_secret.yml")
        || name.ends_with("_secret.json")
        || name.ends_with("_secrets.yaml")
        || name.ends_with("_secrets.yml")
        || name.ends_with("_secrets.json")
}

/// One YAML document inside a multi-doc file with exact 1-based inclusive line numbers.
#[derive(Debug, Clone)]
pub(crate) struct YamlDoc {
    pub(crate) start_line: u32,
    pub(crate) end_line: u32,
    pub(crate) text: String,
}

/// Splits YAML text on `---` document separators with accurate 1-based line numbers.
pub(crate) fn split_yaml_docs(text: &str) -> Vec<YamlDoc> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }

    let mut docs = Vec::new();
    let mut start = 0_usize;
    for (idx, line) in lines.iter().enumerate() {
        // YAML document separators only begin at column 0; indented `---` inside a block scalar
        // must not split the document.
        if !line.starts_with([' ', '\t']) {
            let trimmed = line.trim_end();
            if trimmed == "---" || trimmed.starts_with("--- ") {
                if idx > start {
                    push_yaml_doc(&lines, start, idx, &mut docs);
                }

                start = idx + 1;
            }
        }
    }
    if start < lines.len() {
        push_yaml_doc(&lines, start, lines.len(), &mut docs);
    }

    docs
}

fn push_yaml_doc(lines: &[&str], start: usize, end: usize, out: &mut Vec<YamlDoc>) {
    let mut first = start;
    while first < end {
        let t = lines[first].trim();
        if t.is_empty() || t.starts_with('#') {
            first += 1;
        } else {
            break;
        }
    }
    let mut last = end;
    while last > first {
        let t = lines[last - 1].trim();
        if t.is_empty() || t == "..." {
            last -= 1;
        } else {
            break;
        }
    }
    if first >= last {
        return;
    }

    out.push(YamlDoc {
        start_line: u32::try_from(first + 1).unwrap_or(u32::MAX),
        end_line: u32::try_from(last).unwrap_or(u32::MAX),
        text: lines[first..last].join("\n"),
    });
}

/// Parsed Kubernetes index across non-templated YAML files on HEAD.
#[derive(Default)]
pub(crate) struct K8sIndex {
    pub(crate) workloads: Vec<ParsedWorkload>,
    pub(crate) secrets: Vec<OmittedSecret>,
    pub(crate) config_maps: Vec<ParsedConfigMap>,
    pub(crate) service_accounts: Vec<ParsedRbac>,
    pub(crate) bindings: Vec<ParsedBinding>,
    pub(crate) roles: Vec<ParsedRbac>,
    pub(crate) network_policies: Vec<ParsedNetworkPolicy>,
    pub(crate) monitors: Vec<ParsedMonitor>,
    pub(crate) templates: Vec<TemplatedManifest>,
}

pub(crate) struct ParsedWorkload {
    pub(crate) path: RepoPath,
    pub(crate) blob_oid: GitObjectId,
    pub(crate) end_line: u32,
    pub(crate) safe_span: Option<(u32, u32)>,
    pub(crate) summary: DeploymentSummary,
    pub(crate) identity_strings: Vec<String>,
    pub(crate) pod_labels: BTreeMap<String, String>,
}

pub(crate) struct OmittedSecret {
    pub(crate) path: RepoPath,
    pub(crate) kind: String,
    pub(crate) name: String,
    pub(crate) start_line: u32,
    pub(crate) end_line: u32,
}

pub(crate) struct ParsedConfigMap {
    pub(crate) path: RepoPath,
    pub(crate) name: String,
    pub(crate) keys: Vec<String>,
}

pub(crate) struct ParsedRbac {
    pub(crate) path: RepoPath,
    pub(crate) blob_oid: GitObjectId,
    pub(crate) kind: String,
    pub(crate) name: String,
    pub(crate) namespace: Option<String>,
    pub(crate) start_line: u32,
    pub(crate) end_line: u32,
    pub(crate) actions: Vec<String>,
    pub(crate) resources: Vec<String>,
}

pub(crate) struct ParsedBinding {
    pub(crate) path: RepoPath,
    pub(crate) blob_oid: GitObjectId,
    pub(crate) kind: String,
    pub(crate) name: String,
    pub(crate) namespace: Option<String>,
    pub(crate) start_line: u32,
    pub(crate) end_line: u32,
    pub(crate) subjects: Vec<(String, String, Option<String>)>,
    pub(crate) role_ref: (String, String),
}

pub(crate) struct ParsedNetworkPolicy {
    pub(crate) path: RepoPath,
    pub(crate) blob_oid: GitObjectId,
    pub(crate) name: String,
    pub(crate) namespace: Option<String>,
    pub(crate) start_line: u32,
    pub(crate) end_line: u32,
    pub(crate) pod_selector: BTreeMap<String, String>,
}

pub(crate) struct ParsedMonitor {
    pub(crate) path: RepoPath,
    pub(crate) blob_oid: GitObjectId,
    pub(crate) kind: String,
    pub(crate) name: String,
    pub(crate) namespace: Option<String>,
    pub(crate) start_line: u32,
    pub(crate) end_line: u32,
    pub(crate) selector: BTreeMap<String, String>,
}

pub(crate) struct TemplatedManifest {
    pub(crate) path: RepoPath,
    pub(crate) blob_oid: GitObjectId,
}

pub(crate) struct ServiceInfraOutcome {
    pub(crate) manifests: Vec<AttachedArtifact>,
    pub(crate) permissions: Vec<AttachedArtifact>,
    pub(crate) observability: Vec<AttachedArtifact>,
    pub(crate) deployment_summaries: Vec<DeploymentSummary>,
    pub(crate) permission_summaries: Vec<PermissionSummary>,
    pub(crate) missing_context: Vec<String>,
    pub(crate) attached_files: Vec<RepoPath>,
}

pub(crate) fn collect_service_infra(
    snapshot: &LocalSnapshot,
    svc: &ResolvedService,
    k8s: &K8sIndex,
    all_paths: &[RepoPath],
    has_head_rendered_k8s: bool,
    bounds: RetrievalBounds,
) -> ServiceInfraOutcome {
    let mut state = ServiceInfraCollector::new(snapshot, svc, k8s, has_head_rendered_k8s, bounds);
    state.collect_k8s_workloads();
    state.collect_templates();
    state.collect_secrets_and_configmaps();
    state.collect_dockerfiles_and_scripts(all_paths);
    state.collect_service_accounts();
    let referenced_roles = state.collect_role_bindings();
    state.collect_roles(&referenced_roles);
    state.collect_network_policies();
    state.collect_terraform_and_iam(all_paths);
    state.collect_monitors();
    state.finish()
}

pub(super) struct ServiceInfraCollector<'a> {
    pub(super) snapshot: &'a LocalSnapshot,
    pub(super) head_oid: GitObjectId,
    pub(super) svc: &'a ResolvedService,
    pub(super) k8s: &'a K8sIndex,
    pub(super) has_head_rendered_k8s: bool,
    pub(super) bounds: RetrievalBounds,
    pub(super) manifests: Vec<AttachedArtifact>,
    pub(super) permissions: Vec<AttachedArtifact>,
    pub(super) observability: Vec<AttachedArtifact>,
    pub(super) deployment_summaries: Vec<DeploymentSummary>,
    pub(super) permission_summaries: Vec<PermissionSummary>,
    pub(super) missing_context: Vec<String>,
    pub(super) attached_files: Vec<RepoPath>,
    pub(super) matched_sa: BTreeSet<(String, Option<String>)>,
    pub(super) matched_namespaces: BTreeSet<String>,
    pub(super) matched_labels: BTreeMap<String, String>,
    pub(super) truncated_files: usize,
}

impl<'a> ServiceInfraCollector<'a> {
    fn new(
        snapshot: &'a LocalSnapshot,
        svc: &'a ResolvedService,
        k8s: &'a K8sIndex,
        has_head_rendered_k8s: bool,
        bounds: RetrievalBounds,
    ) -> Self {
        Self {
            snapshot,
            head_oid: snapshot.snapshot.head.clone(),
            svc,
            k8s,
            has_head_rendered_k8s,
            bounds,
            manifests: Vec::new(),
            permissions: Vec::new(),
            observability: Vec::new(),
            deployment_summaries: Vec::new(),
            permission_summaries: Vec::new(),
            missing_context: Vec::new(),
            attached_files: Vec::new(),
            matched_sa: BTreeSet::new(),
            matched_namespaces: BTreeSet::new(),
            matched_labels: BTreeMap::new(),
            truncated_files: 0,
        }
    }

    pub(super) fn explicit_manifest(&self, p: &RepoPath) -> bool {
        self.svc
            .explicit
            .as_ref()
            .is_some_and(|e| e.manifests.iter().any(|g| glob_match(g, p.as_str())))
    }

    pub(super) fn explicit_perm(&self, p: &RepoPath) -> bool {
        self.svc
            .explicit
            .as_ref()
            .is_some_and(|e| e.permissions.iter().any(|g| glob_match(g, p.as_str())))
    }

    pub(super) fn explicit_obs(&self, p: &RepoPath) -> bool {
        self.svc
            .explicit
            .as_ref()
            .is_some_and(|e| e.observability.iter().any(|g| glob_match(g, p.as_str())))
    }

    pub(super) fn has_explicit_manifests(&self) -> bool {
        self.svc
            .explicit
            .as_ref()
            .is_some_and(|e| !e.manifests.is_empty())
    }

    pub(super) fn has_explicit_perms(&self) -> bool {
        self.svc
            .explicit
            .as_ref()
            .is_some_and(|e| !e.permissions.is_empty())
    }

    pub(super) fn colocated(&self, p: &RepoPath) -> bool {
        self.svc
            .package_dirs
            .iter()
            .any(|d| !d.is_empty() && path_in_dir(p.as_str(), d))
    }

    pub(super) fn bounded_end(&self, start_line: u32, end_line: u32) -> u32 {
        end_line.min(start_line.saturating_add(self.bounds.span_lines.saturating_sub(1)))
    }

    pub(super) fn track_file(&mut self, p: &RepoPath) -> bool {
        if self.attached_files.contains(p) {
            return true;
        }

        if self.attached_files.len() >= self.bounds.files {
            self.truncated_files += 1;
            return false;
        }

        self.attached_files.push(p.clone());
        true
    }

    fn finish(mut self) -> ServiceInfraOutcome {
        if self.truncated_files > 0 {
            self.missing_context.push(format!(
                "TRUNCATED: {} additional file(s) for service `{}` omitted by \
                 deploy_context.max_files_per_service ({})",
                self.truncated_files, self.svc.name, self.bounds.files
            ));
        }

        let short_head = DeployContextFacts::short_oid(&self.head_oid);
        if self.deployment_summaries.is_empty() && self.manifests.is_empty() {
            self.missing_context.push(format!(
                "MISSING_DEPLOYMENT_MANIFESTS: no deployment manifest matched service `{}` at \
                 HEAD {short_head}",
                self.svc.name
            ));
        }

        if self.permission_summaries.is_empty() && self.permissions.is_empty() {
            self.missing_context.push(format!(
                "MISSING_PERMISSION_DECLARATIONS: no RBAC, NetworkPolicy or IAM declaration \
                 matched service `{}` at HEAD {short_head}",
                self.svc.name
            ));
        }

        ServiceInfraOutcome {
            manifests: self.manifests,
            permissions: self.permissions,
            observability: self.observability,
            deployment_summaries: self.deployment_summaries,
            permission_summaries: self.permission_summaries,
            missing_context: self.missing_context,
            attached_files: self.attached_files,
        }
    }
}

pub(crate) fn has_ext(path: &str, want: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(want))
}

pub(super) fn collect_json_strings(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) if !s.is_empty() && !out.contains(s) => out.push(s.clone()),
        Value::Array(items) => {
            for item in items {
                if let Some(s) = item.as_str()
                    && !s.is_empty()
                    && !out.iter().any(|x| x == s)
                {
                    out.push(s.to_owned());
                }
            }
        }
        _ => {}
    }
}

pub(super) fn ns_compatible(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => x == y,
        _ => true,
    }
}

pub(super) fn secrets_in_path(secrets: &[OmittedSecret], path: &RepoPath) -> Vec<String> {
    secrets
        .iter()
        .filter(|s| &s.path == path)
        .map(|s| {
            format!(
                "{} `{}` (lines {}-{}): body omitted by secret hygiene",
                s.kind, s.name, s.start_line, s.end_line
            )
        })
        .collect()
}
