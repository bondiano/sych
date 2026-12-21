//! Deployment manifest and permission declaration extraction with per-document YAML slicing,
//! K8s RBAC/`NetworkPolicy` traversal, Terraform/IAM block extraction, Dockerfile parsing, and
//! strict secret hygiene (Secret bodies, `ConfigMap` data, `.tfvars` and literal `env[].value`
//! lines never reach model input).

mod dockerfile;
mod k8s_collect;
mod k8s_index;
mod k8s_rbac;
mod terraform;
#[cfg(test)]
mod tests;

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

/// Splits YAML text on column-0 `---` and `...` document markers with accurate 1-based line
/// numbers, preserving content on `--- <content>` lines and indented `...` lines inside block
/// scalars.
pub(crate) fn split_yaml_docs(text: &str) -> Vec<YamlDoc> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }

    let mut docs = Vec::new();
    let mut cur: Vec<(u32, &str)> = Vec::new();
    for (idx, &line) in lines.iter().enumerate() {
        let line_no = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        if !line.starts_with([' ', '\t']) {
            if let Some(rest) = strip_yaml_doc_marker(line, "---") {
                flush_yaml_doc(&mut cur, &mut docs);
                let content = rest.trim_start();
                if !content.is_empty() && !content.starts_with('#') {
                    cur.push((line_no, content));
                }

                continue;
            }

            if let Some(rest) = strip_yaml_doc_marker(line, "...") {
                let trailing = rest.trim();
                if trailing.is_empty() || trailing.starts_with('#') {
                    flush_yaml_doc(&mut cur, &mut docs);
                    continue;
                }
            }
        }

        cur.push((line_no, line));
    }
    flush_yaml_doc(&mut cur, &mut docs);
    docs
}

fn strip_yaml_doc_marker<'a>(line: &'a str, marker: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(marker)?;
    if rest.is_empty() || rest.starts_with([' ', '\t']) {
        Some(rest)
    } else {
        None
    }
}

fn flush_yaml_doc(cur: &mut Vec<(u32, &str)>, out: &mut Vec<YamlDoc>) {
    let mut first = 0_usize;
    while first < cur.len() {
        let t = cur[first].1.trim();
        if t.is_empty() || t.starts_with('#') {
            first += 1;
        } else {
            break;
        }
    }
    let mut last = cur.len();
    while last > first && cur[last - 1].1.trim().is_empty() {
        last -= 1;
    }
    if first < last {
        let start_line = cur[first].0;
        let end_line = cur[last - 1].0;
        let text = cur[first..last]
            .iter()
            .map(|(_, l)| *l)
            .collect::<Vec<_>>()
            .join("\n");
        out.push(YamlDoc {
            start_line,
            end_line,
            text,
        });
    }

    cur.clear();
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
    pub(super) omitted_files: BTreeSet<RepoPath>,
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
            omitted_files: BTreeSet::new(),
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

    pub(super) fn ns_ok(&self, namespace: Option<&str>) -> bool {
        namespace.is_none_or(|ns| {
            self.matched_namespaces.is_empty() || self.matched_namespaces.contains(ns)
        })
    }

    pub(super) fn track_file(&mut self, p: &RepoPath) -> bool {
        if self.attached_files.contains(p) {
            return true;
        }

        if self.attached_files.len() >= self.bounds.files {
            self.omitted_files.insert(p.clone());
            return false;
        }

        self.attached_files.push(p.clone());
        true
    }

    fn finish(mut self) -> ServiceInfraOutcome {
        if !self.omitted_files.is_empty() {
            self.missing_context.push(format!(
                "TRUNCATED: {} additional file(s) for service `{}` omitted by \
                 deploy_context.max_files_per_service ({})",
                self.omitted_files.len(),
                self.svc.name,
                self.bounds.files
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

pub(super) fn format_omitted_secret(s: &OmittedSecret) -> String {
    format!(
        "{} `{}` (lines {}-{}): body omitted by secret hygiene",
        s.kind, s.name, s.start_line, s.end_line
    )
}

pub(super) fn secrets_in_path(secrets: &[OmittedSecret], path: &RepoPath) -> Vec<String> {
    secrets
        .iter()
        .filter(|s| &s.path == path)
        .map(format_omitted_secret)
        .collect()
}

/// Strips `user[:pass]@` credentials from both scheme-prefixed and scheme-less image references
/// (including passwords containing `/` or `://`) while preserving trailing OCI digest suffixes
/// (`@sha256:...`) and non-digest `@` suffixes (such as `nginx@v2` or `nginx@sha256:`).
pub(super) fn sanitize_image_ref(image: &str) -> String {
    let (prefix, rest) = strip_valid_scheme(image);
    let (without_digest, digest) = split_oci_digest(rest);
    let has_scheme = prefix.is_some();

    let stripped = without_digest
        .rmatch_indices('@')
        .find_map(|(idx, _)| {
            let before = &without_digest[..idx];
            let after = &without_digest[idx + 1..];
            (looks_like_userinfo(before, true)
                && looks_like_authority(after, has_scheme && !before.contains('/')))
            .then_some(after)
        })
        .or_else(|| {
            without_digest.rmatch_indices('@').find_map(|(idx, _)| {
                let before = &without_digest[..idx];
                let after = &without_digest[idx + 1..];
                (looks_like_userinfo(before, false) && !after.is_empty() && !after.ends_with(':'))
                    .then_some(after)
            })
        })
        .unwrap_or(without_digest);

    match prefix {
        Some(scheme) => format!("{scheme}://{stripped}{digest}"),
        None => format!("{stripped}{digest}"),
    }
}

/// Splits an RFC 3986 URI scheme (`[A-Za-z][A-Za-z0-9+.-]*://`) so credentials like
/// `user:pa://ss@host/img` are never mistaken for a scheme.
fn strip_valid_scheme(image: &str) -> (Option<&str>, &str) {
    let Some((scheme, after)) = image.split_once("://") else {
        return (None, image);
    };
    let mut bytes = scheme.bytes();
    let valid = bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    if valid {
        (Some(scheme), after)
    } else {
        (None, image)
    }
}

fn split_oci_digest(reference: &str) -> (&str, &str) {
    const DIGEST_ALGOS: &[&str] = &["sha256", "sha384", "sha512", "blake3", "sha1", "md5"];
    let Some(at) = reference.rfind('@') else {
        return (reference, "");
    };
    let tail = &reference[at + 1..];
    if tail.contains('/') {
        return (reference, "");
    }

    let is_digest = match tail.split_once(':') {
        Some((algo, hex)) => {
            DIGEST_ALGOS.contains(&algo)
                && !hex.is_empty()
                && hex.bytes().all(|b| b.is_ascii_hexdigit())
        }
        None => DIGEST_ALGOS.contains(&tail),
    };
    if is_digest {
        (&reference[..at], &reference[at..])
    } else {
        (reference, "")
    }
}

fn looks_like_userinfo(before: &str, allow_bare_user: bool) -> bool {
    if before.is_empty() {
        return false;
    }

    match before.split_once(':') {
        Some((user, pass)) => !user.contains('/') && !is_port_prefix(pass),
        None => allow_bare_user && !before.contains('/'),
    }
}

fn is_port_prefix(pass: &str) -> bool {
    let Some((port, _)) = pass.split_once('/') else {
        return false;
    };
    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()
}

fn looks_like_authority(after: &str, allow_bare_host: bool) -> bool {
    if after.is_empty() {
        return false;
    }

    if let Some((host, _)) = after.split_once('/') {
        return !host.is_empty();
    }

    if let Some((host, port)) = after.split_once(':') {
        return !host.is_empty()
            && !port.is_empty()
            && port.bytes().all(|b| b.is_ascii_digit())
            && port.parse::<u16>().is_ok();
    }

    allow_bare_host
}
