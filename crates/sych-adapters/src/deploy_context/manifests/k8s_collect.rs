//! Per-service Kubernetes workload, template, secret, `ConfigMap`, and
//! `ServiceMonitor`/`PodMonitor` retrieval.

use sych_core::SourceSide;
use sych_core::deploy_context::{
    ArtifactRevision, AttachedArtifact, ContextCategory, DeploymentSummary,
};

use super::{ServiceInfraCollector, secrets_in_path};
use crate::deploy_context::mapping::{path_matches_tokens, token_matches_identifier};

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
        let has_explicit = self.has_explicit_manifests();
        let mut omitted_overflow = 0_usize;
        for sec in &self.k8s.secrets {
            let belongs = if has_explicit {
                self.explicit_manifest(&sec.path)
            } else {
                self.colocated(&sec.path)
                    || path_matches_tokens(sec.path.as_str(), &self.svc.tokens)
            };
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
            let belongs = if has_explicit {
                self.explicit_manifest(&cm.path)
            } else {
                self.colocated(&cm.path) || path_matches_tokens(cm.path.as_str(), &self.svc.tokens)
            };
            if belongs {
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
