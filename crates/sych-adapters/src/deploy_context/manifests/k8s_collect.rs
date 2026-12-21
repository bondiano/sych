//! Per-service Kubernetes workload, template, secret, `ConfigMap`, RBAC, `NetworkPolicy`, and
//! `ServiceMonitor`/`PodMonitor` retrieval.

use std::collections::BTreeSet;

use sych_core::deploy_context::{
    ArtifactRevision, AttachedArtifact, ContextCategory, DeploymentSummary, PermissionSummary,
};
use sych_core::{GitObjectId, SourceSide};

use super::{ParsedRbac, ServiceInfraCollector, ns_compatible, secrets_in_path};
use crate::deploy_context::mapping::{path_matches_tokens, token_matches_identifier};
use crate::git::LocalSnapshot;

impl ServiceInfraCollector<'_> {
    pub(super) fn collect_k8s_workloads(&mut self) {
        let has_explicit = self.has_explicit_manifests();
        for w in &self.k8s.workloads {
            let belongs = if has_explicit {
                self.explicit_manifest(&w.path)
            } else {
                self.colocated(&w.path)
                    || path_matches_tokens(w.path.as_str(), &self.svc.tokens)
                    || w.identity_strings.iter().any(|id| {
                        self.svc
                            .tokens
                            .iter()
                            .any(|tok| token_matches_identifier(id, tok))
                    })
            };
            if !belongs || !self.track_file(&w.path) {
                continue;
            }

            if let Some(sa) = &w.summary.service_account {
                self.matched_sa
                    .insert((sa.clone(), w.summary.namespace.clone()));
            }

            if let Some(ns) = &w.summary.namespace {
                self.matched_namespaces.insert(ns.clone());
            }

            self.matched_labels.extend(w.pod_labels.clone());
            self.deployment_summaries.push(w.summary.clone());

            if self.manifests.len() < self.bounds.spans {
                let code_ref = w.safe_span.and_then(|(s, e)| {
                    let end = self.bounded_end(s, e);
                    self.snapshot
                        .code_ref(SourceSide::Head, &w.path, s, end)
                        .ok()
                });
                let mut omitted = secrets_in_path(&self.k8s.secrets, &w.path);
                match w.safe_span {
                    None => omitted.push(format!(
                        "{} `{}`: entire document span omitted (literal env value block could \
                         not be isolated)",
                        w.summary.kind, w.summary.name
                    )),
                    Some((_, e)) if e < w.end_line => omitted.push(format!(
                        "{} `{}`: literal env value block excluded from prompt span",
                        w.summary.kind, w.summary.name
                    )),
                    Some(_) => {}
                }

                self.manifests.push(AttachedArtifact {
                    category: ContextCategory::DeploymentManifest,
                    path: w.path.clone(),
                    revision: ArtifactRevision {
                        side: SourceSide::Head,
                        commit_oid: self.head_oid.clone(),
                        blob_oid: Some(w.blob_oid.clone()),
                    },
                    code_ref,
                    summary: format!("{} `{}`", w.summary.kind, w.summary.name),
                    omitted_secrets: omitted,
                });
            }
        }
    }

    pub(super) fn collect_templates(&mut self) {
        let has_explicit = self.has_explicit_manifests();
        for tmpl in &self.k8s.templates {
            let belongs = if has_explicit {
                self.explicit_manifest(&tmpl.path)
            } else {
                self.colocated(&tmpl.path)
                    || path_matches_tokens(tmpl.path.as_str(), &self.svc.tokens)
            };
            if !belongs {
                continue;
            }

            self.deployment_summaries.push(DeploymentSummary {
                kind: "TemplatedManifest".into(),
                name: tmpl
                    .path
                    .as_str()
                    .rsplit('/')
                    .next()
                    .unwrap_or(tmpl.path.as_str())
                    .to_owned(),
                namespace: None,
                service_account: None,
                labels: Vec::new(),
                ports: Vec::new(),
                images: Vec::new(),
                env_names: Vec::new(),
                secret_refs: Vec::new(),
                config_refs: Vec::new(),
                replicas: None,
                strategy: None,
                has_readiness_probe: false,
                templated: true,
                path: tmpl.path.clone(),
                revision: ArtifactRevision {
                    side: SourceSide::Head,
                    commit_oid: self.head_oid.clone(),
                    blob_oid: Some(tmpl.blob_oid.clone()),
                },
            });
            if !self.has_head_rendered_k8s {
                self.missing_context.push(format!(
                    "UNRENDERED_MANIFEST_TEMPLATES: {} contains template expressions (`{{{{`) and \
                     no HEAD-bound rendered manifest was imported; rendered rollout structure and \
                     schema validity are unverified",
                    tmpl.path
                ));
            }
        }
    }

    pub(super) fn collect_secrets_and_configmaps(&mut self) {
        let mut omitted_overflow = 0_usize;
        for sec in &self.k8s.secrets {
            let belongs = self.colocated(&sec.path)
                || path_matches_tokens(sec.path.as_str(), &self.svc.tokens)
                || self.explicit_manifest(&sec.path);
            if belongs
                && !self
                    .manifests
                    .iter()
                    .any(|m| m.path == sec.path && !m.omitted_secrets.is_empty())
            {
                if self.manifests.len() >= self.bounds.spans {
                    omitted_overflow += 1;
                    continue;
                }

                self.manifests.push(AttachedArtifact {
                    category: ContextCategory::DeploymentManifest,
                    path: sec.path.clone(),
                    revision: ArtifactRevision {
                        side: SourceSide::Head,
                        commit_oid: self.head_oid.clone(),
                        blob_oid: None,
                    },
                    code_ref: None,
                    summary: format!("{} `{}` (secret body omitted)", sec.kind, sec.name),
                    omitted_secrets: vec![format!(
                        "{} `{}` (lines {}-{}): body omitted by secret hygiene",
                        sec.kind, sec.name, sec.start_line, sec.end_line
                    )],
                });
            }
        }
        if omitted_overflow > 0 {
            self.missing_context.push(format!(
                "TRUNCATED: {omitted_overflow} additional omitted-secret notice(s) for service \
                 `{}` omitted by deploy_context.max_spans_per_category ({})",
                self.svc.name, self.bounds.spans
            ));
        }

        for cm in &self.k8s.config_maps {
            if self.colocated(&cm.path)
                || path_matches_tokens(cm.path.as_str(), &self.svc.tokens)
                || self.explicit_manifest(&cm.path)
            {
                self.deployment_summaries.push(DeploymentSummary {
                    kind: "ConfigMap".into(),
                    name: cm.name.clone(),
                    namespace: None,
                    service_account: None,
                    labels: Vec::new(),
                    ports: Vec::new(),
                    images: Vec::new(),
                    env_names: cm.keys.clone(),
                    secret_refs: Vec::new(),
                    config_refs: Vec::new(),
                    replicas: None,
                    strategy: None,
                    has_readiness_probe: false,
                    templated: false,
                    path: cm.path.clone(),
                    revision: ArtifactRevision {
                        side: SourceSide::Head,
                        commit_oid: self.head_oid.clone(),
                        blob_oid: None,
                    },
                });
            }
        }
    }

    pub(super) fn collect_service_accounts(&mut self) {
        let has_explicit_perms = self.has_explicit_perms();
        for sa in &self.k8s.service_accounts {
            let belongs = self.matched_sa.iter().any(|(name, ns)| {
                name == &sa.name && ns_compatible(ns.as_deref(), sa.namespace.as_deref())
            }) || (has_explicit_perms && self.explicit_perm(&sa.path))
                || (!has_explicit_perms
                    && (self.colocated(&sa.path)
                        || path_matches_tokens(sa.path.as_str(), &self.svc.tokens)
                        || self
                            .svc
                            .tokens
                            .iter()
                            .any(|tok| token_matches_identifier(&sa.name, tok))));
            if belongs {
                self.matched_sa
                    .insert((sa.name.clone(), sa.namespace.clone()));
                if self.track_file(&sa.path) && self.permissions.len() < self.bounds.spans {
                    push_rbac_artifact(
                        self.snapshot,
                        &self.head_oid,
                        sa,
                        None,
                        self.bounds.span_lines,
                        &mut self.permissions,
                        &mut self.permission_summaries,
                    );
                }
            }
        }
    }

    pub(super) fn collect_role_bindings(&mut self) -> BTreeSet<(String, String, Option<String>)> {
        let has_explicit_perms = self.has_explicit_perms();
        let mut referenced_roles: BTreeSet<(String, String, Option<String>)> = BTreeSet::new();
        for b in &self.k8s.bindings {
            let sa_match = b.subjects.iter().any(|(kind, name, ns)| {
                kind == "ServiceAccount"
                    && self.matched_sa.iter().any(|(sa_name, sa_ns)| {
                        sa_name == name
                            && ns_compatible(
                                ns.as_deref().or(b.namespace.as_deref()),
                                sa_ns.as_deref(),
                            )
                    })
            });
            let belongs = sa_match
                || (has_explicit_perms && self.explicit_perm(&b.path))
                || (!has_explicit_perms && self.colocated(&b.path));
            if !belongs {
                continue;
            }

            if !b.role_ref.1.is_empty() {
                referenced_roles.insert((
                    b.role_ref.0.clone(),
                    b.role_ref.1.clone(),
                    (b.role_ref.0 == "Role")
                        .then(|| b.namespace.clone())
                        .flatten(),
                ));
            }

            if self.track_file(&b.path) && self.permissions.len() < self.bounds.spans {
                let end = self.bounded_end(b.start_line, b.end_line);
                let code_ref = self
                    .snapshot
                    .code_ref(SourceSide::Head, &b.path, b.start_line, end)
                    .ok();
                let rev = ArtifactRevision {
                    side: SourceSide::Head,
                    commit_oid: self.head_oid.clone(),
                    blob_oid: Some(b.blob_oid.clone()),
                };
                let subj = b
                    .subjects
                    .iter()
                    .map(|(k, n, _)| format!("{k}/{n}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                self.permission_summaries.push(PermissionSummary {
                    kind: b.kind.clone(),
                    name: b.name.clone(),
                    namespace: b.namespace.clone(),
                    subject: (!subj.is_empty()).then_some(subj),
                    actions: Vec::new(),
                    resources: vec![format!("{}/{}", b.role_ref.0, b.role_ref.1)],
                    path: b.path.clone(),
                    revision: rev.clone(),
                });
                self.permissions.push(AttachedArtifact {
                    category: ContextCategory::PermissionDeclaration,
                    path: b.path.clone(),
                    revision: rev,
                    code_ref,
                    summary: format!(
                        "{} `{}` -> {}/{}",
                        b.kind, b.name, b.role_ref.0, b.role_ref.1
                    ),
                    omitted_secrets: Vec::new(),
                });
            }
        }
        referenced_roles
    }

    pub(super) fn collect_roles(
        &mut self,
        referenced_roles: &BTreeSet<(String, String, Option<String>)>,
    ) {
        let has_explicit_perms = self.has_explicit_perms();
        for role in &self.k8s.roles {
            let bound = referenced_roles.iter().any(|(kind, name, ns)| {
                kind == &role.kind
                    && name == &role.name
                    && (kind == "ClusterRole"
                        || ns_compatible(ns.as_deref(), role.namespace.as_deref()))
            });
            let belongs = bound
                || (has_explicit_perms && self.explicit_perm(&role.path))
                || (!has_explicit_perms
                    && (self.colocated(&role.path)
                        || path_matches_tokens(role.path.as_str(), &self.svc.tokens)
                        || self
                            .svc
                            .tokens
                            .iter()
                            .any(|tok| token_matches_identifier(&role.name, tok))));
            if belongs && self.track_file(&role.path) && self.permissions.len() < self.bounds.spans
            {
                push_rbac_artifact(
                    self.snapshot,
                    &self.head_oid,
                    role,
                    None,
                    self.bounds.span_lines,
                    &mut self.permissions,
                    &mut self.permission_summaries,
                );
            }
        }
    }

    pub(super) fn collect_network_policies(&mut self) {
        let has_explicit_perms = self.has_explicit_perms();
        for np in &self.k8s.network_policies {
            let ns_ok = np.namespace.as_deref().is_none_or(|ns| {
                self.matched_namespaces.is_empty() || self.matched_namespaces.contains(ns)
            });
            let label_match = ns_ok
                && !np.pod_selector.is_empty()
                && np
                    .pod_selector
                    .iter()
                    .all(|(k, v)| self.matched_labels.get(k) == Some(v));
            let belongs = label_match
                || (has_explicit_perms && self.explicit_perm(&np.path))
                || (!has_explicit_perms && self.colocated(&np.path));
            if belongs && self.track_file(&np.path) && self.permissions.len() < self.bounds.spans {
                let end = self.bounded_end(np.start_line, np.end_line);
                let code_ref = self
                    .snapshot
                    .code_ref(SourceSide::Head, &np.path, np.start_line, end)
                    .ok();
                let rev = ArtifactRevision {
                    side: SourceSide::Head,
                    commit_oid: self.head_oid.clone(),
                    blob_oid: Some(np.blob_oid.clone()),
                };
                self.permission_summaries.push(PermissionSummary {
                    kind: "NetworkPolicy".into(),
                    name: np.name.clone(),
                    namespace: np.namespace.clone(),
                    subject: None,
                    actions: Vec::new(),
                    resources: np
                        .pod_selector
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect(),
                    path: np.path.clone(),
                    revision: rev.clone(),
                });
                self.permissions.push(AttachedArtifact {
                    category: ContextCategory::PermissionDeclaration,
                    path: np.path.clone(),
                    revision: rev,
                    code_ref,
                    summary: format!("NetworkPolicy `{}`", np.name),
                    omitted_secrets: Vec::new(),
                });
            }
        }
    }

    pub(super) fn collect_monitors(&mut self) {
        for mon in &self.k8s.monitors {
            let ns_ok = mon.namespace.as_deref().is_none_or(|ns| {
                self.matched_namespaces.is_empty() || self.matched_namespaces.contains(ns)
            });
            let label_match = ns_ok
                && !mon.selector.is_empty()
                && mon
                    .selector
                    .iter()
                    .all(|(k, v)| self.matched_labels.get(k) == Some(v));
            let belongs = self.explicit_obs(&mon.path)
                || label_match
                || self.colocated(&mon.path)
                || path_matches_tokens(mon.path.as_str(), &self.svc.tokens);
            if belongs && self.track_file(&mon.path) && self.observability.len() < self.bounds.spans
            {
                let end = self.bounded_end(mon.start_line, mon.end_line);
                let code_ref = self
                    .snapshot
                    .code_ref(SourceSide::Head, &mon.path, mon.start_line, end)
                    .ok();
                self.observability.push(AttachedArtifact {
                    category: ContextCategory::ObservabilityContract,
                    path: mon.path.clone(),
                    revision: ArtifactRevision {
                        side: SourceSide::Head,
                        commit_oid: self.head_oid.clone(),
                        blob_oid: Some(mon.blob_oid.clone()),
                    },
                    code_ref,
                    summary: format!("{} `{}`", mon.kind, mon.name),
                    omitted_secrets: Vec::new(),
                });
            }
        }
    }
}

fn push_rbac_artifact(
    snapshot: &LocalSnapshot,
    head_oid: &GitObjectId,
    rbac: &ParsedRbac,
    subject: Option<String>,
    max_span_lines: u32,
    permissions: &mut Vec<AttachedArtifact>,
    summaries: &mut Vec<PermissionSummary>,
) {
    let end = rbac.end_line.min(
        rbac.start_line
            .saturating_add(max_span_lines.saturating_sub(1)),
    );
    let code_ref = snapshot
        .code_ref(SourceSide::Head, &rbac.path, rbac.start_line, end)
        .ok();
    let rev = ArtifactRevision {
        side: SourceSide::Head,
        commit_oid: head_oid.clone(),
        blob_oid: Some(rbac.blob_oid.clone()),
    };
    summaries.push(PermissionSummary {
        kind: rbac.kind.clone(),
        name: rbac.name.clone(),
        namespace: rbac.namespace.clone(),
        subject,
        actions: rbac.actions.clone(),
        resources: rbac.resources.clone(),
        path: rbac.path.clone(),
        revision: rev.clone(),
    });
    permissions.push(AttachedArtifact {
        category: ContextCategory::PermissionDeclaration,
        path: rbac.path.clone(),
        revision: rev,
        code_ref,
        summary: format!("{} `{}`", rbac.kind, rbac.name),
        omitted_secrets: Vec::new(),
    });
}
