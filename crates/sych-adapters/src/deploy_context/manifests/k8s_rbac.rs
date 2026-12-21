//! Per-service Kubernetes RBAC (`ServiceAccount`, `RoleBinding`/`ClusterRoleBinding`,
//! `Role`/`ClusterRole`) and `NetworkPolicy` retrieval.

use std::collections::BTreeSet;

use sych_core::deploy_context::{
    ArtifactRevision, AttachedArtifact, ContextCategory, PermissionSummary,
};
use sych_core::{GitObjectId, SourceSide};

use super::{ParsedRbac, ServiceInfraCollector, ns_compatible};
use crate::deploy_context::mapping::{path_matches_tokens, token_matches_identifier};
use crate::git::LocalSnapshot;

impl ServiceInfraCollector<'_> {
    pub(super) fn collect_service_accounts(&mut self) {
        let has_explicit_perms = self.has_explicit_perms();
        for sa in &self.k8s.service_accounts {
            let belongs = self.matched_sa.iter().any(|(name, ns)| {
                name == &sa.name && ns_compatible(ns.as_deref(), sa.namespace.as_deref())
            }) || (has_explicit_perms && self.explicit_perm(&sa.path))
                || (!has_explicit_perms
                    && self.ns_ok(sa.namespace.as_deref())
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
                    let end = self.bounded_end(sa.start_line, sa.end_line);
                    push_rbac_artifact(
                        self.snapshot,
                        &self.head_oid,
                        sa,
                        None,
                        end,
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
            let binding_ns_ok =
                b.kind == "ClusterRoleBinding" || self.ns_ok(b.namespace.as_deref());
            let belongs = sa_match
                || (has_explicit_perms && self.explicit_perm(&b.path))
                || (!has_explicit_perms && binding_ns_ok && self.colocated(&b.path));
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
                    .map(|(k, n, ns)| match ns.as_deref() {
                        Some(ns) => format!("{k}/{ns}/{n}"),
                        None => format!("{k}/{n}"),
                    })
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
            let role_ns_ok = role.kind == "ClusterRole" || self.ns_ok(role.namespace.as_deref());
            let belongs = bound
                || (has_explicit_perms && self.explicit_perm(&role.path))
                || (!has_explicit_perms
                    && role_ns_ok
                    && (self.colocated(&role.path)
                        || path_matches_tokens(role.path.as_str(), &self.svc.tokens)
                        || self
                            .svc
                            .tokens
                            .iter()
                            .any(|tok| token_matches_identifier(&role.name, tok))));
            if belongs && self.track_file(&role.path) && self.permissions.len() < self.bounds.spans
            {
                let end = self.bounded_end(role.start_line, role.end_line);
                push_rbac_artifact(
                    self.snapshot,
                    &self.head_oid,
                    role,
                    None,
                    end,
                    &mut self.permissions,
                    &mut self.permission_summaries,
                );
            }
        }
    }

    pub(super) fn collect_network_policies(&mut self) {
        let has_explicit_perms = self.has_explicit_perms();
        for np in &self.k8s.network_policies {
            let ns_ok = self.ns_ok(np.namespace.as_deref());
            let label_match = ns_ok
                && !np.pod_selector.is_empty()
                && np
                    .pod_selector
                    .iter()
                    .all(|(k, v)| self.matched_labels.get(k) == Some(v));
            let belongs = label_match
                || (has_explicit_perms && self.explicit_perm(&np.path))
                || (!has_explicit_perms
                    && ns_ok
                    && (self.colocated(&np.path)
                        || path_matches_tokens(np.path.as_str(), &self.svc.tokens)
                        || self
                            .svc
                            .tokens
                            .iter()
                            .any(|tok| token_matches_identifier(&np.name, tok))));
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
}

fn push_rbac_artifact(
    snapshot: &LocalSnapshot,
    head_oid: &GitObjectId,
    rbac: &ParsedRbac,
    subject: Option<String>,
    end_line: u32,
    permissions: &mut Vec<AttachedArtifact>,
    summaries: &mut Vec<PermissionSummary>,
) {
    let code_ref = snapshot
        .code_ref(SourceSide::Head, &rbac.path, rbac.start_line, end_line)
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
