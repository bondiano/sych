//! Per-service Dockerfile and deployment shell script discovery for allowlisted summary and
//! #246 `hadolint`/`shellcheck` reuse.

use std::mem;

use sych_core::deploy_context::{
    ArtifactRevision, AttachedArtifact, ContextCategory, DeploymentSummary,
};
use sych_core::{RepoPath, SourceSide};

use super::{ServiceInfraCollector, is_denied_secret_infra_path};
use crate::deploy_context::mapping::{ResolvedService, path_matches_tokens};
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
            } else if lint::is_shell_script(self.snapshot, path.as_str()) {
                let belongs = if has_explicit {
                    self.explicit_manifest(path)
                } else {
                    self.colocated(path)
                };
                if belongs {
                    let _ = self.track_file(path);
                }
            }
        }
    }
}

fn dockerfile_references_service(text: &str, svc: &ResolvedService) -> bool {
    let active_lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect();

    for dir in &svc.package_dirs {
        if !dir.is_empty()
            && active_lines
                .iter()
                .any(|line| line_contains_path_dir(line, dir))
        {
            return true;
        }
    }

    active_lines.iter().any(|line| {
        let lower = line.to_ascii_lowercase();
        (lower.contains("cargo ")
            || lower.contains("go build")
            || lower.contains("copy ")
            || lower.contains("copy\t")
            || lower.contains("workdir ")
            || lower.contains("workdir\t"))
            && svc
                .tokens
                .iter()
                .filter(|tok| !tok.is_empty())
                .any(|tok| line_contains_path_dir(&lower, tok))
    })
}

fn line_contains_path_dir(line: &str, dir: &str) -> bool {
    let bytes = line.as_bytes();
    let is_path_char = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.');
    let mut offset = 0;
    while let Some(pos) = line[offset..].find(dir) {
        let start = offset + pos;
        let end = start + dir.len();
        let left_ok = start == 0 || !is_path_char(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_path_char(bytes[end]);
        if left_ok && right_ok {
            return true;
        }

        let step = line[start..].chars().next().map_or(1, char::len_utf8);
        offset = start + step;
    }
    false
}

fn parse_dockerfile_summary(text: &str) -> (Vec<u16>, Vec<String>) {
    let mut ports = Vec::new();
    let mut env_names = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let mut words = trimmed.split_whitespace();
        let Some(keyword) = words.next() else {
            continue;
        };
        if keyword.eq_ignore_ascii_case("EXPOSE") {
            for tok in words {
                for item in tok.split(',') {
                    let raw_port = item.split('/').next().unwrap_or(item);
                    if let Ok(port) = raw_port.parse::<u16>()
                        && !ports.contains(&port)
                    {
                        ports.push(port);
                    }
                }
            }
        } else if keyword.eq_ignore_ascii_case("ENV") {
            let rest = trimmed[keyword.len()..].trim_start();
            let args = split_dockerfile_args(rest);
            if let Some(first_arg) = args.first() {
                let first_assignment = first_arg.contains('=');
                let mut push_name = |name: &str| {
                    if !name.is_empty() && !env_names.iter().any(|x| x == name) {
                        env_names.push(name.to_owned());
                    }
                };
                push_name(first_arg.split('=').next().unwrap_or_default());
                if first_assignment {
                    for arg in &args[1..] {
                        if let Some((name, _)) = arg.split_once('=') {
                            push_name(name);
                        }
                    }
                }
            }
        }
    }
    (ports, env_names)
}

fn split_dockerfile_args(rest: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escape = false;
    for ch in rest.chars() {
        if escape {
            current.push(ch);
            escape = false;
            continue;
        }

        if ch == '\\' && quote != Some('\'') {
            escape = true;
            continue;
        }

        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                current.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !current.is_empty() {
                args.push(mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        args.push(current);
    }

    args
}

fn safe_dockerfile_end_line(text: &str, max_span_lines: u32) -> Option<u32> {
    let total = u32::try_from(text.lines().count()).unwrap_or(0);
    if total == 0 {
        return None;
    }

    Some(total.min(max_span_lines))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use sych_core::deploy_context::MappingSource;

    use super::*;

    #[test]
    fn dockerfile_reference_ignores_comment_lines() {
        let svc = ResolvedService {
            name: "orders".into(),
            source: MappingSource::PackageManifest,
            package_dirs: vec!["services/orders".into()],
            tokens: BTreeSet::from(["orders".to_owned()]),
            changed_paths: Vec::new(),
            explicit: None,
        };
        let comment_only = "\
FROM rust:1.94-slim
# copy services/orders config for reference only
COPY services/billing /app/billing
";
        assert!(!dockerfile_references_service(comment_only, &svc));

        let sibling = "FROM rust:1.94-slim\nCOPY services/orders-extra /app\n";
        assert!(!dockerfile_references_service(sibling, &svc));

        let real_ref = "\
FROM rust:1.94-slim
COPY services/orders /app/orders
";
        assert!(dockerfile_references_service(real_ref, &svc));
    }

    #[test]
    fn parse_dockerfile_summary_handles_tabs_commas_and_multi_env() {
        let df = "\
FROM alpine
EXPOSE\t8080,8443/tcp 9090
ENV\tLOG_LEVEL=info RUST_LOG=debug
ENV CFLAGS -DFOO=1
ENV QUOTED=\"a b=c\" AFTER_QUOTED=1
";
        let (ports, envs) = parse_dockerfile_summary(df);
        assert_eq!(ports, [8080, 8443, 9090]);
        assert_eq!(
            envs,
            ["LOG_LEVEL", "RUST_LOG", "CFLAGS", "QUOTED", "AFTER_QUOTED"]
        );
    }
}
