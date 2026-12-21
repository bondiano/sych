//! Kubernetes YAML indexing and safe allowlisted workload/RBAC parsing on `HEAD`.

use std::collections::BTreeMap;

use serde_json::Value;
use sych_core::deploy_context::{ArtifactRevision, DeploymentSummary};
use sych_core::{GitObjectId, RepoPath, SourceSide};

use super::{
    K8sIndex, OmittedSecret, ParsedBinding, ParsedConfigMap, ParsedMonitor, ParsedNetworkPolicy,
    ParsedRbac, ParsedWorkload, TemplatedManifest, YamlDoc, collect_json_strings, has_ext,
    is_denied_secret_infra_path, split_yaml_docs,
};
use crate::git::LocalSnapshot;

const K8S_WORKLOADS: &[&str] = &[
    "Deployment",
    "StatefulSet",
    "DaemonSet",
    "Job",
    "CronJob",
    "Pod",
];
const K8S_SECRET_KINDS: &[&str] = &["Secret", "SealedSecret", "SopsSecret"];

/// Scans YAML manifests on HEAD into a safe allowlisted `K8sIndex` (no secret values retained).
pub(crate) fn index_k8s(snapshot: &LocalSnapshot, all_paths: &[RepoPath]) -> K8sIndex {
    let mut index = K8sIndex::default();
    let head_oid = snapshot.snapshot.head.clone();
    let options = serde_saphyr::options! {
        with_snippet: false,
        strict_booleans: true,
        leading_zero_numbers_as_strings: true,
        non_finite_float_policy: serde_saphyr::NonFiniteFloatPolicy::PassThrough,
        budget: serde_saphyr::budget! {
            max_documents: 256,
            max_nodes: 250_000,
            max_events: 1_000_000,
        },
    };

    for path in all_paths {
        let s = path.as_str();
        if !has_ext(s, "yaml") && !has_ext(s, "yml") {
            continue;
        }

        if is_denied_secret_infra_path(s) {
            index.secrets.push(OmittedSecret {
                path: path.clone(),
                kind: "SecretFile".into(),
                name: s.rsplit('/').next().unwrap_or(s).to_owned(),
                start_line: 1,
                end_line: 1,
            });
            continue;
        }

        let Ok((blob_oid, text)) = snapshot.blob(SourceSide::Head, path) else {
            continue;
        };
        if !(text.contains("apiVersion:") && text.contains("kind:")) {
            continue;
        }

        if text.contains("{{") {
            index.templates.push(TemplatedManifest {
                path: path.clone(),
                blob_oid,
            });
            continue;
        }

        for doc in split_yaml_docs(&text) {
            let Ok(v) = serde_saphyr::from_str_with_options::<Value>(&doc.text, options.clone())
            else {
                continue;
            };
            index_k8s_doc(&mut index, path, &head_oid, &blob_oid, &doc, &v);
        }
    }

    index
}

fn index_k8s_doc(
    index: &mut K8sIndex,
    path: &RepoPath,
    head_oid: &GitObjectId,
    blob_oid: &GitObjectId,
    doc: &YamlDoc,
    v: &Value,
) {
    let Some(kind) = v.get("kind").and_then(Value::as_str) else {
        return;
    };
    let name = str_at(v, &["metadata", "name"]).unwrap_or("?").to_owned();
    let namespace = str_at(v, &["metadata", "namespace"]).map(str::to_owned);

    if K8S_SECRET_KINDS.contains(&kind) {
        index.secrets.push(OmittedSecret {
            path: path.clone(),
            kind: kind.to_owned(),
            name,
            start_line: doc.start_line,
            end_line: doc.end_line,
        });
    } else if kind == "ConfigMap" {
        let keys = v["data"]
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        index.config_maps.push(ParsedConfigMap {
            path: path.clone(),
            name,
            keys,
        });
    } else if K8S_WORKLOADS.contains(&kind) {
        index
            .workloads
            .push(parse_workload(v, kind, path, head_oid, blob_oid, doc));
    } else if kind == "ServiceAccount" {
        index.service_accounts.push(ParsedRbac {
            path: path.clone(),
            blob_oid: blob_oid.clone(),
            kind: kind.to_owned(),
            name,
            namespace,
            start_line: doc.start_line,
            end_line: doc.end_line,
            actions: Vec::new(),
            resources: Vec::new(),
        });
    } else if matches!(kind, "Role" | "ClusterRole") {
        let (actions, resources) = rbac_rules(v);
        index.roles.push(ParsedRbac {
            path: path.clone(),
            blob_oid: blob_oid.clone(),
            kind: kind.to_owned(),
            name,
            namespace,
            start_line: doc.start_line,
            end_line: doc.end_line,
            actions,
            resources,
        });
    } else if matches!(kind, "RoleBinding" | "ClusterRoleBinding") {
        index
            .bindings
            .push(parse_binding(v, kind, path, blob_oid, doc, name, namespace));
    } else if kind == "NetworkPolicy" {
        index.network_policies.push(ParsedNetworkPolicy {
            path: path.clone(),
            blob_oid: blob_oid.clone(),
            name,
            namespace,
            start_line: doc.start_line,
            end_line: doc.end_line,
            pod_selector: label_map(&v["spec"]["podSelector"]["matchLabels"]),
        });
    } else if matches!(kind, "ServiceMonitor" | "PodMonitor") {
        index.monitors.push(ParsedMonitor {
            path: path.clone(),
            blob_oid: blob_oid.clone(),
            kind: kind.to_owned(),
            name,
            namespace,
            start_line: doc.start_line,
            end_line: doc.end_line,
            selector: label_map(&v["spec"]["selector"]["matchLabels"]),
        });
    }
}

fn parse_binding(
    v: &Value,
    kind: &str,
    path: &RepoPath,
    blob_oid: &GitObjectId,
    doc: &YamlDoc,
    name: String,
    namespace: Option<String>,
) -> ParsedBinding {
    let subjects = v["subjects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            Some((
                s.get("kind")?.as_str()?.to_owned(),
                s.get("name")?.as_str()?.to_owned(),
                s.get("namespace")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            ))
        })
        .collect();
    let role_ref = (
        str_at(v, &["roleRef", "kind"]).unwrap_or("Role").to_owned(),
        str_at(v, &["roleRef", "name"]).unwrap_or("").to_owned(),
    );
    ParsedBinding {
        path: path.clone(),
        blob_oid: blob_oid.clone(),
        kind: kind.to_owned(),
        name,
        namespace,
        start_line: doc.start_line,
        end_line: doc.end_line,
        subjects,
        role_ref,
    }
}

#[derive(Default)]
struct ContainerFields {
    ports: Vec<u16>,
    images: Vec<String>,
    env_names: Vec<String>,
    secret_refs: Vec<String>,
    config_refs: Vec<String>,
    identity_strings: Vec<String>,
    has_readiness: bool,
    has_literal_env_value: bool,
}

fn collect_container_fields(pod: &Value) -> ContainerFields {
    let mut fields = ContainerFields {
        secret_refs: names(&pod["volumes"], &["secret", "secretName"]),
        config_refs: names(&pod["volumes"], &["configMap", "name"]),
        ..ContainerFields::default()
    };
    let containers = ["initContainers", "containers"]
        .iter()
        .flat_map(|k| pod[*k].as_array().into_iter().flatten());

    for c in containers {
        if let Some(cname) = c.get("name").and_then(Value::as_str) {
            fields.identity_strings.push(cname.to_owned());
        }

        if let Some(img) = c.get("image").and_then(Value::as_str) {
            let safe_img = sanitize_image_ref(img);
            if let Some(tail) = image_service_tail(&safe_img) {
                fields.identity_strings.push(tail);
            }

            fields.images.push(safe_img);
        }

        if c.get("readinessProbe").is_some() {
            fields.has_readiness = true;
        }

        for p in c["ports"].as_array().into_iter().flatten() {
            if let Some(port) = p["containerPort"]
                .as_u64()
                .and_then(|v| u16::try_from(v).ok())
                && !fields.ports.contains(&port)
            {
                fields.ports.push(port);
            }
        }
        for e in c["env"].as_array().into_iter().flatten() {
            if let Some(en) = e.get("name").and_then(Value::as_str)
                && !fields.env_names.iter().any(|x| x == en)
            {
                fields.env_names.push(en.to_owned());
            }

            if e.get("value").is_some_and(|v| !v.is_null()) {
                fields.has_literal_env_value = true;
            }
        }
        fields
            .secret_refs
            .extend(names(&c["env"], &["valueFrom", "secretKeyRef", "name"]));
        fields
            .secret_refs
            .extend(names(&c["envFrom"], &["secretRef", "name"]));
        fields
            .config_refs
            .extend(names(&c["env"], &["valueFrom", "configMapKeyRef", "name"]));
        fields
            .config_refs
            .extend(names(&c["envFrom"], &["configMapRef", "name"]));
    }

    fields.secret_refs.sort();
    fields.secret_refs.dedup();
    fields.config_refs.sort();
    fields.config_refs.dedup();
    fields
}

fn parse_workload(
    doc: &Value,
    kind: &str,
    path: &RepoPath,
    head_oid: &GitObjectId,
    blob_oid: &GitObjectId,
    yaml_doc: &YamlDoc,
) -> ParsedWorkload {
    let spec = &doc["spec"];
    let pod = match kind {
        "Pod" => spec,
        "CronJob" => &spec["jobTemplate"]["spec"]["template"]["spec"],
        _ => &spec["template"]["spec"],
    };
    let pod_meta_labels = match kind {
        "Pod" => label_map(&doc["metadata"]["labels"]),
        "CronJob" => label_map(&spec["jobTemplate"]["spec"]["template"]["metadata"]["labels"]),
        _ => label_map(&spec["template"]["metadata"]["labels"]),
    };
    let mut pod_labels = label_map(&doc["metadata"]["labels"]);
    pod_labels.extend(pod_meta_labels);

    let name = str_at(doc, &["metadata", "name"]).unwrap_or("?").to_owned();
    let namespace = str_at(doc, &["metadata", "namespace"]).map(str::to_owned);
    let service_account = str_at(pod, &["serviceAccountName"])
        .or_else(|| str_at(pod, &["serviceAccount"]))
        .map(str::to_owned);

    let mut fields = collect_container_fields(pod);
    let mut identity_strings = vec![name.clone()];
    for key in [
        "app",
        "app.kubernetes.io/name",
        "app.kubernetes.io/component",
        "service",
    ] {
        if let Some(val) = pod_labels.get(key) {
            identity_strings.push(val.clone());
        }
    }
    identity_strings.append(&mut fields.identity_strings);

    let labels: Vec<String> = pod_labels.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let safe_span = safe_workload_span(yaml_doc, fields.has_literal_env_value);
    let summary = DeploymentSummary {
        kind: kind.to_owned(),
        name,
        namespace,
        service_account,
        labels,
        ports: fields.ports,
        images: fields.images,
        env_names: fields.env_names,
        secret_refs: fields.secret_refs,
        config_refs: fields.config_refs,
        replicas: spec["replicas"].as_u64(),
        strategy: str_at(spec, &["strategy", "type"])
            .or_else(|| str_at(spec, &["updateStrategy", "type"]))
            .map(str::to_owned),
        has_readiness_probe: fields.has_readiness,
        templated: false,
        path: path.clone(),
        revision: ArtifactRevision {
            side: SourceSide::Head,
            commit_oid: head_oid.clone(),
            blob_oid: Some(blob_oid.clone()),
        },
    };
    ParsedWorkload {
        path: path.clone(),
        blob_oid: blob_oid.clone(),
        end_line: yaml_doc.end_line,
        safe_span,
        summary,
        identity_strings,
        pod_labels,
    }
}

/// Computes a safe line span inside a K8s workload document that excludes any `env:` block
/// containing literal `value:` entries. Fails closed (`None`) if the parsed YAML AST detected a
/// literal `env[].value` that line scanning could not isolate cleanly.
fn safe_workload_span(doc: &YamlDoc, ast_has_literal_env: bool) -> Option<(u32, u32)> {
    let lines: Vec<&str> = doc.text.lines().collect();
    let mut env_ranges: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if let Some((key_col, inline_value)) = parse_env_key_line(lines[i]) {
            let start = i;
            i += 1;
            let mut has_literal_value = inline_value;
            while i < lines.len() {
                let raw = lines[i];
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    i += 1;
                    continue;
                }

                let ind = raw.len() - raw.trim_start().len();
                let same_col_seq = ind == key_col && trimmed.starts_with("- ");
                if ind <= key_col && !same_col_seq {
                    break;
                }

                if line_has_literal_yaml_value(trimmed) {
                    has_literal_value = true;
                }

                i += 1;
            }
            if has_literal_value {
                env_ranges.push((start, i));
            }
        } else {
            i += 1;
        }
    }

    if env_ranges.is_empty() {
        return (!ast_has_literal_env).then_some((doc.start_line, doc.end_line));
    }

    let first_env = env_ranges[0].0;
    if first_env == 0 {
        return None;
    }

    Some((
        doc.start_line,
        doc.start_line
            .saturating_add(u32::try_from(first_env - 1).unwrap_or(0)),
    ))
}

/// Detects `env:`, `- env:`, `"env":`, `'env':` key lines and returns `(key_column, inline_has_value)`.
fn parse_env_key_line(line: &str) -> Option<(usize, bool)> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') {
        return None;
    }

    let base_indent = line.len() - trimmed.len();
    let (key_col, rest) = if let Some(after_dash) = trimmed.strip_prefix("- ") {
        let extra = after_dash.len() - after_dash.trim_start().len();
        (base_indent + 2 + extra, after_dash.trim_start())
    } else {
        (base_indent, trimmed)
    };

    let after_key = rest
        .strip_prefix("env:")
        .or_else(|| rest.strip_prefix("\"env\":"))
        .or_else(|| rest.strip_prefix("'env':"))?;
    let valid_delim = after_key.is_empty() || after_key.starts_with([' ', '\t', '[', '{', '#']);
    if !valid_delim {
        return None;
    }

    let code_part = after_key.split('#').next().unwrap_or("");
    Some((key_col, line_has_literal_yaml_value(code_part)))
}

fn line_has_literal_yaml_value(trimmed: &str) -> bool {
    if trimmed.starts_with('#') {
        return false;
    }

    let stripped = trimmed.strip_prefix("- ").unwrap_or(trimmed).trim_start();
    stripped.starts_with("value:")
        || stripped.starts_with("\"value\":")
        || stripped.starts_with("'value':")
        || stripped.contains(" value:")
        || stripped.contains("{value:")
        || stripped.contains("\"value\":")
        || stripped.contains("'value':")
}

fn rbac_rules(doc: &Value) -> (Vec<String>, Vec<String>) {
    let mut actions = Vec::new();
    let mut resources = Vec::new();
    for rule in doc["rules"].as_array().into_iter().flatten() {
        collect_json_strings(&rule["verbs"], &mut actions);
        collect_json_strings(&rule["resources"], &mut resources);
    }
    (actions, resources)
}

fn str_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    path.iter().try_fold(v, |v, k| v.get(k))?.as_str()
}

fn names(items: &Value, path: &[&str]) -> Vec<String> {
    items
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| str_at(i, path).map(str::to_owned))
        .collect()
}

fn label_map(v: &Value) -> BTreeMap<String, String> {
    v.as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(k, val)| Some((k.clone(), val.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

/// Strips `user[:pass]@` credentials from both scheme-prefixed and scheme-less image references
/// while preserving OCI digest suffixes (`@sha256:...`) after the registry/path separator.
fn sanitize_image_ref(image: &str) -> String {
    let (prefix, rest) = match image.split_once("://") {
        Some((scheme, after)) => (Some(scheme), after),
        None => (None, image),
    };
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let stripped = if let Some((_, host)) = authority.rsplit_once('@') {
        format!("{host}{}", &rest[authority_end..])
    } else {
        rest.to_owned()
    };

    match prefix {
        Some(scheme) => format!("{scheme}://{stripped}"),
        None => stripped,
    }
}

fn image_service_tail(image: &str) -> Option<String> {
    let without_digest = image.split('@').next().unwrap_or(image);
    let last_seg = without_digest.rsplit('/').next()?;
    let name = last_seg.split(':').next().unwrap_or(last_seg).trim();
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_yaml_docs_preserves_exact_one_based_line_numbers() {
        let yaml = "\
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: orders
---
apiVersion: v1
kind: Secret
metadata:
  name: orders-creds
stringData:
  password: secret-value
";
        let docs = split_yaml_docs(yaml);
        assert_eq!(docs.len(), 2);
        assert_eq!((docs[0].start_line, docs[0].end_line), (2, 5));
        assert_eq!((docs[1].start_line, docs[1].end_line), (7, 12));
    }

    #[test]
    fn safe_workload_span_excludes_literal_env_value_blocks() {
        let doc = YamlDoc {
            start_line: 1,
            end_line: 12,
            text: "\
apiVersion: apps/v1
kind: Deployment
metadata:
  name: orders
spec:
  template:
    spec:
      containers:
        - name: orders
          env:
            - name: UNUSUAL_CUSTOM_KEY
              value: \"canary-secret-123\""
                .into(),
        };
        assert_eq!(safe_workload_span(&doc, true), Some((1, 9)));
    }

    #[test]
    fn safe_workload_span_handles_dash_env_quoted_env_same_indent_and_comments() {
        let dash_env = YamlDoc {
            start_line: 1,
            end_line: 8,
            text: "\
spec:
  containers:
    - env:
        - name: K
          value: \"secret\"
      name: orders"
                .into(),
        };
        assert_eq!(safe_workload_span(&dash_env, true), Some((1, 2)));

        let same_indent = YamlDoc {
            start_line: 1,
            end_line: 6,
            text: "\
spec:
  containers:
    - name: orders
      \"env\":
      - name: K
        value: \"secret\""
                .into(),
        };
        assert_eq!(safe_workload_span(&same_indent, true), Some((1, 3)));

        let comment_only = YamlDoc {
            start_line: 1,
            end_line: 6,
            text: "\
spec:
  containers:
    - name: orders
      env:
        # value: placeholder
        - name: K
          valueFrom: {secretKeyRef: {name: s, key: k}}"
                .into(),
        };
        assert_eq!(safe_workload_span(&comment_only, false), Some((1, 6)));
    }

    #[test]
    fn sanitize_image_ref_strips_credentials_and_keeps_digests() {
        assert_eq!(
            sanitize_image_ref("user:pass@registry.internal/team/app:1.2"),
            "registry.internal/team/app:1.2"
        );
        assert_eq!(
            sanitize_image_ref("https://user:pass@registry.internal/team/app:1.2"),
            "https://registry.internal/team/app:1.2"
        );
        assert_eq!(
            sanitize_image_ref("ghcr.io/acme/orders@sha256:deadbeef"),
            "ghcr.io/acme/orders@sha256:deadbeef"
        );
    }
}
