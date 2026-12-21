//! Terraform deployment/IAM block extraction and standalone IAM JSON policy retrieval.

use serde_json::Value;
use sych_core::deploy_context::{
    ArtifactRevision, AttachedArtifact, ContextCategory, DeploymentSummary, PermissionSummary,
};
use sych_core::{CodeRef, RepoPath, SourceSide};

use super::{ServiceInfraCollector, collect_json_strings, has_ext, is_denied_secret_infra_path};
use crate::deploy_context::mapping::{path_matches_tokens, token_matches_identifier};

const TF_DEPLOY_RESOURCES: &[&str] = &[
    "aws_ecs_service",
    "aws_ecs_task_definition",
    "aws_lambda_function",
    "kubernetes_deployment",
    "kubernetes_deployment_v1",
    "kubernetes_stateful_set",
    "kubernetes_stateful_set_v1",
    "google_cloud_run_service",
    "google_cloud_run_v2_service",
    "helm_release",
];

const TF_PERMISSION_RESOURCES: &[&str] = &[
    "aws_iam_role",
    "aws_iam_policy",
    "aws_iam_role_policy",
    "aws_iam_role_policy_attachment",
    "aws_iam_policy_document",
    "google_project_iam_member",
    "google_project_iam_binding",
    "google_service_account_iam_member",
    "google_service_account_iam_binding",
    "azurerm_role_assignment",
];

pub(crate) struct TfBlock {
    pub(crate) resource_type: String,
    pub(crate) resource_name: String,
    pub(crate) start_line: u32,
    pub(crate) end_line: u32,
    pub(crate) body: String,
}

impl ServiceInfraCollector<'_> {
    pub(super) fn collect_terraform_and_iam(&mut self, all_paths: &[RepoPath]) {
        for path in all_paths {
            let s = path.as_str();
            if is_denied_secret_infra_path(s) {
                continue;
            }

            if has_ext(s, "tf") {
                self.collect_terraform_file(path);
            } else if has_ext(s, "json") {
                let lower = s.to_ascii_lowercase();
                if lower.contains("iam") || lower.contains("policy") || self.explicit_perm(path) {
                    self.collect_iam_json_file(path);
                }
            }
        }
    }

    fn collect_terraform_file(&mut self, path: &RepoPath) {
        let Ok((blob_oid, text)) = self.snapshot.blob(SourceSide::Head, path) else {
            return;
        };
        let has_explicit_manifests = self.has_explicit_manifests();
        let has_explicit_perms = self.has_explicit_perms();

        for block in parse_tf_blocks(&text) {
            let is_deploy = TF_DEPLOY_RESOURCES.contains(&block.resource_type.as_str());
            let is_perm = TF_PERMISSION_RESOURCES.contains(&block.resource_type.as_str());
            if !is_deploy && !is_perm {
                continue;
            }

            let explicit_match = if is_deploy && has_explicit_manifests {
                Some(self.explicit_manifest(path))
            } else if is_perm && has_explicit_perms {
                Some(self.explicit_perm(path))
            } else {
                None
            };
            let belongs = explicit_match.unwrap_or_else(|| {
                self.colocated(path)
                    || path_matches_tokens(path.as_str(), &self.svc.tokens)
                    || self
                        .svc
                        .tokens
                        .iter()
                        .any(|tok| token_matches_identifier(&block.resource_name, tok))
            });
            if !belongs || !self.track_file(path) {
                continue;
            }

            let rev = ArtifactRevision {
                side: SourceSide::Head,
                commit_oid: self.head_oid.clone(),
                blob_oid: Some(blob_oid.clone()),
            };
            let end = block.end_line.min(
                block
                    .start_line
                    .saturating_add(self.bounds.span_lines.saturating_sub(1)),
            );
            let code_ref = self
                .snapshot
                .code_ref(SourceSide::Head, path, block.start_line, end)
                .ok();
            if is_deploy {
                self.record_terraform_deploy(path, &block, rev, code_ref);
            } else if is_perm {
                self.record_terraform_perm(path, &block, rev, code_ref);
            }
        }
    }

    fn record_terraform_deploy(
        &mut self,
        path: &RepoPath,
        block: &TfBlock,
        rev: ArtifactRevision,
        code_ref: Option<CodeRef>,
    ) {
        self.deployment_summaries.push(DeploymentSummary {
            kind: block.resource_type.clone(),
            name: block.resource_name.clone(),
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
            templated: false,
            path: path.clone(),
            revision: rev.clone(),
        });
        if self.manifests.len() < self.bounds.spans {
            self.manifests.push(AttachedArtifact {
                category: ContextCategory::DeploymentManifest,
                path: path.clone(),
                revision: rev,
                code_ref,
                summary: format!("Terraform {}.{}", block.resource_type, block.resource_name),
                omitted_secrets: Vec::new(),
            });
        }
    }

    fn record_terraform_perm(
        &mut self,
        path: &RepoPath,
        block: &TfBlock,
        rev: ArtifactRevision,
        code_ref: Option<CodeRef>,
    ) {
        self.permission_summaries.push(PermissionSummary {
            kind: block.resource_type.clone(),
            name: block.resource_name.clone(),
            namespace: None,
            subject: None,
            actions: extract_tf_quoted_list(&block.body, "actions"),
            resources: extract_tf_quoted_list(&block.body, "resources"),
            path: path.clone(),
            revision: rev.clone(),
        });
        if self.permissions.len() < self.bounds.spans {
            self.permissions.push(AttachedArtifact {
                category: ContextCategory::PermissionDeclaration,
                path: path.clone(),
                revision: rev,
                code_ref,
                summary: format!(
                    "Terraform IAM {}.{}",
                    block.resource_type, block.resource_name
                ),
                omitted_secrets: Vec::new(),
            });
        }
    }

    fn collect_iam_json_file(&mut self, path: &RepoPath) {
        let belongs = if self.has_explicit_perms() {
            self.explicit_perm(path)
        } else {
            self.colocated(path) || path_matches_tokens(path.as_str(), &self.svc.tokens)
        };
        if !belongs {
            return;
        }

        let Ok((blob_oid, text)) = self.snapshot.blob(SourceSide::Head, path) else {
            return;
        };
        let Ok(val) = serde_json::from_str::<Value>(&text) else {
            return;
        };
        let statements: Vec<&Value> = match val.get("Statement") {
            Some(Value::Array(items)) => items.iter().collect(),
            Some(obj @ Value::Object(_)) => vec![obj],
            _ => return,
        };
        if !self.track_file(path) {
            return;
        }

        let mut actions = Vec::new();
        let mut resources = Vec::new();
        for st in statements {
            collect_json_strings(&st["Action"], &mut actions);
            collect_json_strings(&st["Resource"], &mut resources);
        }
        let rev = ArtifactRevision {
            side: SourceSide::Head,
            commit_oid: self.head_oid.clone(),
            blob_oid: Some(blob_oid),
        };
        let total_lines = u32::try_from(text.lines().count()).unwrap_or(1).max(1);
        let end = total_lines.min(self.bounds.span_lines);
        let code_ref = self.snapshot.code_ref(SourceSide::Head, path, 1, end).ok();
        let s = path.as_str();
        self.permission_summaries.push(PermissionSummary {
            kind: "IamPolicy".into(),
            name: s.rsplit('/').next().unwrap_or(s).to_owned(),
            namespace: None,
            subject: None,
            actions,
            resources,
            path: path.clone(),
            revision: rev.clone(),
        });
        if self.permissions.len() < self.bounds.spans {
            self.permissions.push(AttachedArtifact {
                category: ContextCategory::PermissionDeclaration,
                path: path.clone(),
                revision: rev,
                code_ref,
                summary: format!("IAM policy JSON for `{}`", self.svc.name),
                omitted_secrets: Vec::new(),
            });
        }
    }
}

/// Brace-balanced Terraform `resource` / `data` block extractor with exact 1-based line numbers
/// and multi-line `/* ... */` block comment tracking.
pub(crate) fn parse_tf_blocks(text: &str) -> Vec<TfBlock> {
    let lines: Vec<&str> = text.lines().collect();
    let mut blocks = Vec::new();
    let mut in_block_comment = false;
    let mut i = 0;
    while i < lines.len() {
        if !in_block_comment
            && let Some((res_type, res_name)) = parse_tf_header(lines[i].trim_start())
        {
            let start = i;
            let mut depth = brace_delta(lines[i], &mut in_block_comment);
            i += 1;
            while i < lines.len() && depth > 0 {
                depth += brace_delta(lines[i], &mut in_block_comment);
                i += 1;
            }
            let end = i.max(start + 1);
            blocks.push(TfBlock {
                resource_type: res_type,
                resource_name: res_name,
                start_line: u32::try_from(start + 1).unwrap_or(u32::MAX),
                end_line: u32::try_from(end).unwrap_or(u32::MAX),
                body: lines[start..end].join("\n"),
            });
        } else {
            let _ = brace_delta(lines[i], &mut in_block_comment);
            i += 1;
        }
    }
    blocks
}

fn parse_tf_header(trimmed: &str) -> Option<(String, String)> {
    let rest = trimmed
        .strip_prefix("resource ")
        .or_else(|| trimmed.strip_prefix("data "))?
        .trim_start();
    let rest = rest.strip_prefix('"')?;
    let (res_type, rest) = rest.split_once('"')?;
    let rest = rest.trim_start().strip_prefix('"')?;
    let (res_name, rest) = rest.split_once('"')?;
    rest.contains('{')
        .then(|| (res_type.to_owned(), res_name.to_owned()))
}

fn brace_delta(line: &str, in_block_comment: &mut bool) -> i32 {
    let mut delta = 0_i32;
    let mut in_str = false;
    let mut escape = false;
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        let next = chars.get(i + 1).copied();
        if *in_block_comment {
            if ch == '*' && next == Some('/') {
                *in_block_comment = false;
                i += 2;
                continue;
            }

            i += 1;
            continue;
        }

        if escape {
            escape = false;
            i += 1;
            continue;
        }

        if ch == '\\' && in_str {
            escape = true;
            i += 1;
            continue;
        }

        if ch == '"' {
            in_str = !in_str;
            i += 1;
            continue;
        }

        if !in_str {
            if ch == '#' || (ch == '/' && next == Some('/')) {
                break;
            }

            if ch == '/' && next == Some('*') {
                *in_block_comment = true;
                i += 2;
                continue;
            }

            match ch {
                '{' => delta += 1,
                '}' => delta -= 1,
                _ => {}
            }
        }

        i += 1;
    }
    delta
}

/// Extracts quoted string items from single-line or multi-line HCL list attributes matching
/// exact attribute name `key` (`key = [...]`).
pub(super) fn extract_tf_quoted_list(body: &str, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_list = false;
    for line in body.lines() {
        let trimmed = line.trim();
        let scan = if in_list {
            Some(trimmed)
        } else if let Some((lhs, rhs)) = trimmed.split_once('=')
            && lhs.trim() == key
        {
            Some(rhs)
        } else {
            None
        };

        let Some(slice) = scan else {
            continue;
        };

        let mut rest = slice;
        while let Some(start) = rest.find('"') {
            let after = &rest[start + 1..];
            let Some(end) = after.find('"') else { break };
            let item = after[..end].trim();
            if !item.is_empty() && !out.iter().any(|x| x == item) {
                out.push(item.to_owned());
            }

            rest = &after[end + 1..];
        }

        if in_list {
            if slice.contains(']') {
                in_list = false;
            }
        } else if slice.contains('[') && !slice.contains(']') {
            in_list = true;
        }
    }
    out
}
