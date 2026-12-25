//! Normalized CI evidence section in a Markdown review report: clickable links to original
//! jobs, revision binding, environment/config digests, `#219` reuse provenance, and explicit
//! `UNKNOWN` mismatch reasons.

use std::fmt::Write;

use sych_core::{CiBindingKind, CiCheckRun, CiFacts, CiMatchStatus, CiOrigin, safe_http_url};

use super::{md, md_code, tag};

fn job_label(name: &str, url: Option<&str>) -> String {
    match url.and_then(safe_http_url) {
        Some(safe) => format!("[{}]({safe})", md(name)),
        None => md(name),
    }
}

fn binding_label(binding: CiBindingKind, target_tip: Option<&str>) -> String {
    match (binding, target_tip) {
        (CiBindingKind::SourceHead, _) => "SOURCE_HEAD".into(),
        (CiBindingKind::MergeResult, Some(t)) => {
            let short = &t[..t.len().min(12)];
            format!("MERGE_RESULT (target `{short}`)")
        }
        (CiBindingKind::MergeResult, None) => "MERGE_RESULT".into(),
        (CiBindingKind::Unverified, _) => "UNVERIFIED".into(),
    }
}

pub(super) fn ci_evidence(out: &mut String, ci_facts: &[CiFacts], ci_checks: &[CiCheckRun]) {
    if ci_facts.is_empty() && ci_checks.is_empty() {
        return;
    }

    out.push_str("\n## CI evidence\n\n");

    for check in ci_checks {
        let label = job_label(&check.name, check.job_url.as_deref());
        let status_label = match &check.match_status {
            CiMatchStatus::Matched => "MATCHED".to_owned(),
            CiMatchStatus::Unmatched { reasons } => {
                let codes: Vec<&str> = reasons.iter().map(|r| r.gap_code()).collect();
                format!("UNKNOWN ({})", codes.join(", "))
            }
        };
        let binding = binding_label(
            check.revision.binding,
            check.revision.target_tip_sha.as_deref(),
        );
        let _ = write!(
            out,
            "- **{}** {} ({}, {}, binding {binding}",
            status_label,
            label,
            check.provider.as_str(),
            tag(&check.outcome),
        );
        if check.retried_count > 0 {
            let _ = write!(out, ", retried {}x", check.retried_count);
        }

        if let Some(allow_fail) = check.allow_failure {
            let _ = write!(out, ", allow_failure={allow_fail}");
        }

        if let Some(reused) = check.reused_from {
            let _ = write!(out, ", reused from {reused}");
        }

        out.push_str(")\n");
        if let Some(reason) = &check.failure_reason {
            let _ = writeln!(out, "  - failure reason: {}", md_code(reason));
        }

        if let Some(cfg) = &check.command_config.config_sha256 {
            let _ = writeln!(out, "  - config digest: `{cfg}`");
        }

        if let CiMatchStatus::Unmatched { reasons } = &check.match_status {
            for reason in reasons {
                let _ = writeln!(
                    out,
                    "  - unmatched ({}): {}",
                    reason.gap_code(),
                    md(reason.detail())
                );
            }
        }

        for lim in &check.limitations {
            let _ = writeln!(out, "  - limitation: {}", md(lim));
        }
    }

    for report in ci_facts {
        let link_name = report
            .origin
            .as_ref()
            .map_or(report.report.as_str(), |o| o.job_name.as_str());
        let label = job_label(link_name, report.job_url().as_deref());
        let binding = match &report.origin {
            Some(o) => binding_label(o.binding, o.target_tip_sha.as_deref()),
            None if report.head_bound() => "LOCAL_MANIFEST".into(),
            None => "UNBOUND".into(),
        };
        let _ = write!(
            out,
            "- report {} ({}, {}, binding {binding}, tests {}, diagnostics {}",
            label,
            md(&report.report),
            tag(&report.format),
            report.tests.len(),
            report.diagnostics.len(),
        );
        if let Some(origin) = &report.origin {
            write_origin_suffix(out, origin);
        }

        out.push_str(")\n");
        if let Some(cfg) = report
            .origin
            .as_ref()
            .and_then(|o| o.config_sha256.as_ref())
        {
            let _ = writeln!(out, "  - config digest: `{cfg}`");
        }

        for lim in &report.limitations {
            let _ = writeln!(out, "  - limitation: {}", md(lim));
        }
    }
}

fn write_origin_suffix(out: &mut String, origin: &CiOrigin) {
    if origin.retried_count > 0 {
        let _ = write!(out, ", retried {}x", origin.retried_count);
    }

    if let Some(reused) = origin.reused_from {
        let _ = write!(out, ", reused from {reused}");
    }
}
