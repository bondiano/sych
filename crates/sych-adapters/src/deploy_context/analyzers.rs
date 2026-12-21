//! Bridges deployment context retrieval with pinned #246 analyzers (`kubeconform`, `hadolint`,
//! `shellcheck`, `arbitre`, `zizmor`) and imported CI infrastructure artifacts
//! (`kubernetes_rendered`, `terraform_plan`).

use sych_core::deploy_context::AnalyzerSummary;
use sych_core::kubernetes::EvidenceStage;
use sych_core::{CiFacts, LintFacts, RepoPath};

use crate::git::LocalSnapshot;
use crate::lint;
use crate::semantic::Options;

/// Reuses already-collected `LintFacts` and invokes pinned #246 analyzers on attached unchanged
/// service files when `options` is provided.
pub(crate) fn run_analyzers(
    snapshot: &LocalSnapshot,
    options: Option<&Options<'_>>,
    attached_files: &[RepoPath],
    existing_lint: &[LintFacts],
) -> Vec<AnalyzerSummary> {
    lint::analyze_attached_infra(snapshot, options, attached_files, existing_lint)
}

/// Summarizes imported `kubernetes_rendered` and `terraform_plan` CI artifacts with explicit
/// revision binding (`HEAD-bound` vs `STALE/UNBOUND`) and evidence stage.
pub(crate) fn summarize_imported_infra(ci: &[CiFacts]) -> (Vec<String>, bool) {
    let mut lines = Vec::new();
    let mut has_head_rendered_k8s = false;
    for report in ci {
        let is_head_bound = report.head_bound();
        let bound = if is_head_bound {
            "HEAD-bound"
        } else {
            "STALE/UNBOUND"
        };
        let rev: String = report.manifest.as_ref().map_or_else(
            || "unknown-oid".to_owned(),
            |m| {
                let hex = m.tested_oid.rsplit(':').next().unwrap_or(&m.tested_oid);
                hex.chars().take(12).collect()
            },
        );

        if let Some(k8s) = &report.kubernetes {
            if is_head_bound {
                has_head_rendered_k8s = true;
            }

            let stage = match k8s.stage {
                EvidenceStage::Rendered => "rendered",
                EvidenceStage::DryRun => "dry_run",
                EvidenceStage::Runtime => "runtime",
            };
            let kinds = if k8s.unsupported_kinds.is_empty() {
                String::new()
            } else {
                const MAX_SHOWN: usize = 10;
                let shown: Vec<&str> = k8s
                    .unsupported_kinds
                    .iter()
                    .take(MAX_SHOWN)
                    .map(String::as_str)
                    .collect();
                let extra = k8s.unsupported_kinds.len().saturating_sub(MAX_SHOWN);
                if extra > 0 {
                    format!("; unchecked CRDs: {} (+{extra} more)", shown.join(", "))
                } else {
                    format!("; unchecked CRDs: {}", shown.join(", "))
                }
            };
            lines.push(format!(
                "kubernetes_rendered `{}` ({bound}, tested_oid {rev}, stage={stage}): {} \
                 object(s){kinds}",
                report.report,
                k8s.objects.len()
            ));
        }

        if let Some(tf) = &report.terraform {
            let destructive = tf
                .resource_changes
                .iter()
                .filter(|c| c.destructive())
                .count();
            lines.push(format!(
                "terraform_plan `{}` ({bound}, tested_oid {rev}, format {}): {} resource \
                 change(s) ({destructive} destructive)",
                report.report,
                tf.format_version,
                tf.resource_changes.len()
            ));
        }
    }
    (lines, has_head_rendered_k8s)
}
