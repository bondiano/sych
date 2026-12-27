//! Markdown and terminal summary renderers for `#363` task requirements checks.

use std::fmt::Write as _;

use sych_core::ReportCodeLinks;
use sych_core::requirements::{RequirementStatus, RequirementsReport};

use super::{code_ref, list, md, terminal_line};

/// Renders a concise terminal summary of task requirements checks.
pub(super) fn write_summary_requirements(out: &mut String, report: &RequirementsReport) {
    let c = report.counts();
    let _ = writeln!(
        out,
        "Requirements ({}): {} MET, {} PARTIAL, {} MISSING, {} CHECK_MANUALLY",
        terminal_line(&report.source_label),
        c.met,
        c.partial,
        c.missing,
        c.check_manually
    );
    for row in report
        .rows
        .iter()
        .filter(|r| r.status != RequirementStatus::Met)
        .take(5)
    {
        let reason = row
            .manual_reason
            .as_deref()
            .map(|r| format!(" [{}]", terminal_line(r)))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "- [{}] {} ({}) {}{reason}",
            row.status.as_str(),
            terminal_line(&row.criterion_id),
            row.source_lines.display(),
            terminal_line(&row.text)
        );
    }
}

/// Renders the `## Task requirements` Markdown section with an evidence-linked table.
pub(super) fn write_markdown_requirements(
    out: &mut String,
    report: &RequirementsReport,
    links: Option<&ReportCodeLinks>,
) {
    let c = report.counts();
    out.push_str("\n## Task requirements\n\n");
    let _ = writeln!(
        out,
        "- source: {} (`{}`)",
        md(&report.source_label),
        report.document_sha256
    );
    let _ = writeln!(
        out,
        "- counts: {} MET, {} PARTIAL, {} MISSING, {} CHECK\\_MANUALLY\n",
        c.met, c.partial, c.missing, c.check_manually
    );
    if let Some(note) = &report.truncation_note {
        let _ = writeln!(out, "- truncation: {}\n", md(note));
    }

    out.push_str("| ID | Lines | Requirement | Status | Evidence | Rationale / Question |\n");
    out.push_str("| --- | --- | --- | --- | --- | --- |\n");
    for row in &report.rows {
        let mut ev_parts: Vec<String> = row.anchors.iter().map(|r| code_ref(r, links)).collect();
        for id in &row.evidence_ids {
            ev_parts.push(format!("`{id}`"));
        }
        let evidence = if ev_parts.is_empty() {
            "—".to_owned()
        } else {
            table_cell(&ev_parts.join(", "))
        };
        let mut notes = md(&row.rationale);
        if let Some(reason) = &row.manual_reason {
            let _ = write!(notes, " (`{}`)", md(reason));
        }

        if let Some(q) = &row.remaining_question {
            let _ = write!(notes, " Question: {}", md(q));
        }

        if let Some(rt) = &row.runtime_check {
            let _ = write!(
                notes,
                " Runtime: **{}** — {}",
                rt.verdict.as_str(),
                md(&rt.detail)
            );
        }

        let _ = writeln!(
            out,
            "| {} | {} | {} | **{}** | {} | {} |",
            table_cell(&md(&row.criterion_id)),
            row.source_lines.display(),
            table_cell(&md(&row.text)),
            row.status.as_str(),
            evidence,
            table_cell(&notes),
        );
    }

    if !report.dropped_citations.is_empty() {
        out.push_str("\nDropped or rejected citations:\n\n");
        list(out, report.dropped_citations.iter().map(|s| md(s)));
    }

    if !report.gaps.is_empty() {
        out.push_str("\nRequirements check gaps:\n\n");
        list(out, report.gaps.iter().map(|s| md(s)));
    }
}

fn table_cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}
