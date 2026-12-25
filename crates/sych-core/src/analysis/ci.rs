//! Bounded normalized CI check/job summary block for discovery and verification prompts.
//! Surfaces matched, reused, and unmatched/unknown CI checks together with original job links
//! so models never treat skipped, stale, or infrastructure-failed checks as passing.

use std::fmt::Write;

use super::context::Context;
use crate::model::DataBlock;
use crate::{CiBindingKind, CiCheckRun, CiMatchStatus};

/// Adds a structured CI check/job summary DATA block when `checks` is non-empty.
pub fn add_ci_checks(context: &mut Context, checks: &[CiCheckRun]) {
    if checks.is_empty() {
        return;
    }

    let mut out = String::new();
    for check in checks {
        let binding = match check.revision.binding {
            CiBindingKind::SourceHead => "SOURCE_HEAD",
            CiBindingKind::MergeResult => "MERGE_RESULT",
            CiBindingKind::Unverified => "UNVERIFIED",
        };
        let match_label = match &check.match_status {
            CiMatchStatus::Matched => "MATCHED".to_owned(),
            CiMatchStatus::Unmatched { reasons } => {
                let codes: Vec<&str> = reasons.iter().map(|r| r.gap_code()).collect();
                format!("UNKNOWN/UNMATCHED ({})", codes.join(", "))
            }
        };
        let reused = check
            .reused_from
            .map_or_else(String::new, |id| format!(" [reused from {id}]"));
        let allow_fail = match check.allow_failure {
            Some(true) => " allow_failure=true",
            Some(false) => " allow_failure=false",
            None => "",
        };
        let retries = if check.retried_count > 0 {
            format!(" retries={}", check.retried_count)
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            "- [{}] `{}` ({}, outcome={:?}, binding={binding}{allow_fail}{retries}){reused}",
            match_label,
            check.name,
            check.provider.as_str(),
            check.outcome,
        );
        if let Some(url) = check.safe_job_url() {
            let _ = writeln!(out, "  job_url: {url}");
        }

        if let Some(reason) = &check.failure_reason {
            let _ = writeln!(out, "  failure_reason: {reason}");
        }

        if let Some(cfg) = &check.command_config.config_sha256 {
            let _ = writeln!(out, "  config_sha256: {cfg}");
        }
    }

    context.blocks.push(DataBlock {
        label: "normalized CI checks and job results (only MATCHED completed checks are valid \
                evidence; UNKNOWN/UNMATCHED, skipped, stale, or infrastructure-failed checks \
                never prove correctness)"
            .into(),
        content: out,
    });
}
