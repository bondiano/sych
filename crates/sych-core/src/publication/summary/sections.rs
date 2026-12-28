//! Advisory summary sections for kept regression checks (`#362`) and explicit task requirements (`#363`).

use std::fmt::Write;

use crate::ReviewLanguage;
use crate::kept_checks::{KeptCheckReplayResult, KeptCheckReplayStatus};
use crate::requirements::RequirementsReport;
use crate::revision_link::RevisionContinuityCounts;

use super::super::prose::prose;
use super::super::tr;

pub(super) fn revision_continuity_section(
    out: &mut String,
    counts: &RevisionContinuityCounts,
    language: ReviewLanguage,
) {
    if counts.advice_revisions == 0 && counts.confirmed_advice_regressions == 0 {
        return;
    }

    let mut parts = Vec::new();
    if counts.confirmed_advice_regressions > 0 {
        parts.push(format!(
            "{} {}",
            counts.confirmed_advice_regressions,
            tr(
                language,
                "confirmed regression(s) from applied advice",
                "подтверждённых регрессий от применённого совета"
            )
        ));
    }

    if counts.advice_revisions > 0 {
        parts.push(format!(
            "{} {}",
            counts.advice_revisions,
            tr(
                language,
                "earlier suggestion(s) revised",
                "пересмотренных прошлых советов"
            )
        ));
    }

    let _ = writeln!(
        out,
        "\n**{}:** {}",
        tr(
            language,
            "Earlier advice continuity",
            "Связь с прошлыми советами"
        ),
        parts.join(" · ")
    );
}

pub(super) fn kept_checks_section(
    out: &mut String,
    results: &[KeptCheckReplayResult],
    language: ReviewLanguage,
) {
    if results.is_empty() {
        return;
    }

    let _ = writeln!(
        out,
        "\n#### {} ({})\n",
        tr(
            language,
            "Kept regression checks",
            "Сохранённые регрессионные проверки"
        ),
        results.len()
    );
    for item in results {
        let status = match item.status {
            KeptCheckReplayStatus::Passed => "PASSED".to_owned(),
            KeptCheckReplayStatus::ReintroducedRegression => "REINTRODUCED_REGRESSION".to_owned(),
            KeptCheckReplayStatus::StaleBaseline => "STALE_BASELINE".to_owned(),
            KeptCheckReplayStatus::Inconclusive { reason } => format!("INCONCLUSIVE ({reason:?})"),
            KeptCheckReplayStatus::Skipped { reason } => format!("SKIPPED ({reason:?})"),
        };
        let origin = match item.source_change_number {
            Some(pr) => format!("PR #{pr}, finding `{}`", item.source_finding_id),
            None => format!("finding `{}`", item.source_finding_id),
        };
        let _ = writeln!(
            out,
            "- **{status}** `{}` ({origin}): {} — {}",
            item.check_id,
            prose(&item.title),
            prose(&item.detail)
        );
    }
}

pub(super) fn requirements_section(
    out: &mut String,
    report: &RequirementsReport,
    language: ReviewLanguage,
) {
    let c = report.counts();
    let _ = writeln!(
        out,
        "\n#### {} ({}: {} MET, {} PARTIAL, {} MISSING, {} CHECK\\_MANUALLY)\n",
        tr(language, "Task requirements", "Требования задачи"),
        prose(&report.source_label),
        c.met,
        c.partial,
        c.missing,
        c.check_manually
    );
    for row in &report.rows {
        let anchors: Vec<String> = row
            .anchors
            .iter()
            .map(|a| format!("{}:{}-{}", a.path, a.start_line, a.end_line))
            .collect();
        let evidence = if anchors.is_empty() {
            String::new()
        } else {
            format!(" ({})", anchors.join(", "))
        };
        let extra = match (&row.manual_reason, &row.remaining_question) {
            (Some(reason), Some(q)) => format!(" [{reason}] {}", prose(q)),
            (Some(reason), None) => format!(" [{reason}]"),
            (None, Some(q)) => format!(" — {}", prose(q)),
            (None, None) => String::new(),
        };
        let runtime = row
            .runtime_check
            .as_ref()
            .map(|rt| {
                format!(
                    " · runtime: **{}** ({})",
                    rt.verdict.as_str(),
                    prose(&rt.detail)
                )
            })
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "- **{}** `{}` ({}) {}: {}{}{}{}",
            row.status.as_str(),
            prose(&row.criterion_id),
            row.source_lines.display(),
            prose(&row.text),
            prose(&row.rationale),
            evidence,
            extra,
            runtime
        );
    }
    if let Some(note) = &report.truncation_note {
        let _ = writeln!(out, "\n_{}_", prose(note));
    }
}
