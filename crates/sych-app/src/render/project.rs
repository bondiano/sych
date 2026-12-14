//! Terminal summary and Markdown renderers for `--project` file selection and advisory
//! synthesis.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use sych_core::{Finding, FindingId, ProjectReviewMeta};

use super::{md, terminal_line};

/// Prints selected project files, continuation count, and advisory synthesis in terminal summary.
pub(super) fn write_summary_project(
    out: &mut String,
    meta: &ProjectReviewMeta,
    findings: &[Finding],
) {
    let mut header = format!(
        "Project selection: {} selected (window {}d, cap {})",
        meta.selected.len(),
        meta.window_days,
        meta.max_units
    );
    if !meta.carried_forward.is_empty() {
        let _ = write!(header, ", {} carried forward", meta.carried_forward.len());
    }

    if let Some(prev) = meta.continued_from {
        let _ = write!(header, ", continued from {prev}");
    }

    let _ = writeln!(out, "{header}");
    for s in meta.selected.iter().take(6) {
        let _ = writeln!(
            out,
            "- #{} {} — {}",
            s.rank,
            terminal_line(s.path.as_str()),
            terminal_line(&s.reason)
        );
    }
    if meta.selected.len() > 6 {
        let _ = writeln!(out, "- ... {} more selected files", meta.selected.len() - 6);
    }

    let Some(syn) = &meta.synthesis else {
        return;
    };
    let titles: BTreeMap<FindingId, &str> =
        findings.iter().map(|f| (f.id, f.title.as_str())).collect();
    out.push_str("Advice (advisory synthesis; does not change verdict or coverage):\n");
    if !syn.summary.is_empty() {
        let _ = writeln!(out, "  {}", terminal_line(&syn.summary));
    }

    for theme in &syn.themes {
        let refs: Vec<String> = theme
            .finding_ids
            .iter()
            .map(|id| match titles.get(id) {
                Some(title) => format!("{} ({})", id, terminal_line(title)),
                None => id.to_string(),
            })
            .collect();
        let _ = writeln!(
            out,
            "- {}. {} — {} [{}]",
            theme.priority,
            terminal_line(&theme.title),
            terminal_line(&theme.recommendation),
            refs.join("; ")
        );
    }
}

/// Prints selected project files and advisory synthesis sections in Markdown output.
pub(super) fn write_markdown_project(
    out: &mut String,
    meta: &ProjectReviewMeta,
    findings: &[Finding],
) {
    if let Some(syn) = &meta.synthesis {
        out.push_str(
            "\n## Advice (advisory synthesis)\n\n\
             > Advice only: groups verified findings and static facts; never changes the verdict \
             or coverage.\n\n",
        );
        if !syn.summary.is_empty() {
            let _ = writeln!(out, "{}\n", md(&syn.summary));
        }

        let titles: BTreeMap<FindingId, &str> =
            findings.iter().map(|f| (f.id, f.title.as_str())).collect();
        for theme in &syn.themes {
            let _ = writeln!(
                out,
                "### {}. {}\n\n{}\n",
                theme.priority,
                md(&theme.title),
                md(&theme.recommendation)
            );
            for id in &theme.finding_ids {
                match titles.get(id) {
                    Some(title) => {
                        let _ = writeln!(out, "- `{id}`: {}", md(title));
                    }
                    None => {
                        let _ = writeln!(out, "- `{id}`");
                    }
                }
            }
            out.push('\n');
        }
    }

    out.push_str("\n## Selected files\n\n");
    let _ = writeln!(
        out,
        "- window: {} days, max units: {}, selected: {}, carried forward: {}",
        meta.window_days,
        meta.max_units,
        meta.selected.len(),
        meta.carried_forward.len()
    );
    if let Some(prev) = meta.continued_from {
        let _ = writeln!(out, "- continued from: {prev}");
    }

    out.push('\n');
    for s in &meta.selected {
        let _ = writeln!(
            out,
            "- **#{}** `{}` ({}): {}",
            s.rank,
            md(s.path.as_str()),
            md(&s.bucket),
            md(&s.reason)
        );
    }
}
