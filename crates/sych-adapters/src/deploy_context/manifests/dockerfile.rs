//! Per-service Dockerfile and deployment shell script discovery for allowlisted summary and
//! #246 `hadolint`/`shellcheck` reuse.

use sych_core::deploy_context::{
    ArtifactRevision, AttachedArtifact, ContextCategory, DeploymentSummary,
};
use sych_core::{RepoPath, SourceSide};

use super::{ServiceInfraCollector, is_denied_secret_infra_path};
use crate::deploy_context::mapping::{
    ResolvedService, path_matches_tokens, token_matches_identifier,
};
use crate::lint;

impl ServiceInfraCollector<'_> {
    pub(super) fn collect_dockerfiles_and_scripts(&mut self, all_paths: &[RepoPath]) {
        let has_explicit = self.has_explicit_manifests();
        for path in all_paths {
            if is_denied_secret_infra_path(path.as_str()) {
                continue;
            }

            if lint::is_dockerfile(path.as_str()) {
                let Ok((blob_oid, text)) = self.snapshot.blob(SourceSide::Head, path) else {
                    continue;
                };
                let belongs = if has_explicit {
                    self.explicit_manifest(path)
                } else {
                    self.colocated(path)
                        || path_matches_tokens(path.as_str(), &self.svc.tokens)
                        || dockerfile_references_service(&text, self.svc)
                };
                if belongs && self.track_file(path) {
                    let (ports, env_names) = parse_dockerfile_summary(&text);
                    self.deployment_summaries.push(DeploymentSummary {
                        kind: "Dockerfile".into(),
                        name: self.svc.name.clone(),
                        namespace: None,
                        service_account: None,
                        labels: Vec::new(),
                        ports,
                        images: Vec::new(),
                        env_names,
                        secret_refs: Vec::new(),
                        config_refs: Vec::new(),
                        replicas: None,
                        strategy: None,
                        has_readiness_probe: false,
                        templated: false,
                        path: path.clone(),
                        revision: ArtifactRevision {
                            side: SourceSide::Head,
                            commit_oid: self.head_oid.clone(),
                            blob_oid: Some(blob_oid.clone()),
                        },
                    });
                    if self.manifests.len() < self.bounds.spans {
                        let end = safe_dockerfile_end_line(&text, self.bounds.span_lines);
                        let code_ref = end.and_then(|e| {
                            self.snapshot.code_ref(SourceSide::Head, path, 1, e).ok()
                        });
                        self.manifests.push(AttachedArtifact {
                            category: ContextCategory::DeploymentManifest,
                            path: path.clone(),
                            revision: ArtifactRevision {
                                side: SourceSide::Head,
                                commit_oid: self.head_oid.clone(),
                                blob_oid: Some(blob_oid),
                            },
                            code_ref,
                            summary: format!("Dockerfile for `{}`", self.svc.name),
                            omitted_secrets: Vec::new(),
                        });
                    }
                }
            } else if lint::is_shell_script(self.snapshot, path.as_str())
                && (self.colocated(path) || self.explicit_manifest(path))
            {
                let _ = self.track_file(path);
            }
        }
    }
}

fn dockerfile_references_service(text: &str, svc: &ResolvedService) -> bool {
    for dir in &svc.package_dirs {
        if !dir.is_empty() && text.contains(dir) {
            return true;
        }
    }
    text.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        (lower.contains("cargo ")
            || lower.contains("go build")
            || lower.contains("copy ")
            || lower.contains("workdir "))
            && svc
                .tokens
                .iter()
                .any(|tok| token_matches_identifier(&lower, tok))
    })
}

fn parse_dockerfile_summary(text: &str) -> (Vec<u16>, Vec<String>) {
    let mut ports = Vec::new();
    let mut env_names = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let upper = trimmed.to_ascii_uppercase();
        if upper.starts_with("EXPOSE ") {
            for tok in trimmed.split_whitespace().skip(1) {
                let raw_port = tok.split('/').next().unwrap_or(tok);
                if let Ok(port) = raw_port.parse::<u16>()
                    && !ports.contains(&port)
                {
                    ports.push(port);
                }
            }
        } else if upper.starts_with("ENV ")
            && let Some(rest) = trimmed.get(4..)
        {
            let name = rest
                .trim_start()
                .split(['=', ' ', '\t'])
                .next()
                .unwrap_or_default();
            if !name.is_empty() && !env_names.iter().any(|x| x == name) {
                env_names.push(name.to_owned());
            }
        }
    }
    (ports, env_names)
}

fn safe_dockerfile_end_line(text: &str, max_span_lines: u32) -> Option<u32> {
    let total = u32::try_from(text.lines().count()).unwrap_or(0);
    if total == 0 {
        return None;
    }

    Some(total.min(max_span_lines))
}
