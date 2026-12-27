//! The text of one finding, shared by its inline comment and the summary: a severity badge,
//! the explanation, when it happens and what follows, the suggested action and a prompt a
//! coding agent can act on. Inline it is a priority and one paragraph of explanation and
//! consequence; the when conditions stay in the summary, under the finding's line, and the result.

use std::fmt::Write;

use super::prose::prose;
use super::tr;
use crate::architecture::PICTURE;
use crate::{Finding, FindingCategory, ReviewLanguage, RevisionRelation, Severity, SourceSide};

/// The severity with a colour dot; severity names stay English in every language.
pub(crate) const fn badge(severity: Severity) -> &'static str {
    match severity {
        Severity::Critical => "🔴 Critical",
        Severity::High => "🟠 High",
        Severity::Medium => "🟡 Medium",
        Severity::Low => "🔵 Low",
        Severity::Info => "⚪ Info",
    }
}

/// The reviewer's priority of an inline comment: `P0` is the most urgent.
const fn priority(severity: Severity) -> &'static str {
    match severity {
        Severity::Critical => "P0",
        Severity::High => "P1",
        Severity::Medium => "P2",
        Severity::Low => "P3",
        Severity::Info => "P4",
    }
}

pub(crate) const fn category(language: ReviewLanguage, category: FindingCategory) -> &'static str {
    match category {
        FindingCategory::Defect => tr(language, "Bug", "Ошибка"),
        FindingCategory::RuleViolation => tr(language, "Rule violation", "Нарушение правила"),
        FindingCategory::Improvement => tr(language, "Improvement", "Улучшение"),
        FindingCategory::Nit => tr(language, "Nit", "Мелочь"),
    }
}

/// `path:start-end` of the first anchor.
pub(crate) fn lines(finding: &Finding) -> Option<String> {
    finding.anchors.first().map(|r| {
        if r.start_line < r.end_line {
            format!("{}:{}-{}", r.path.as_str(), r.start_line, r.end_line)
        } else {
            format!("{}:{}", r.path.as_str(), r.start_line)
        }
    })
}

/// A fence longer than any backtick run in `text`, so model prose cannot close it.
pub fn fence(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    "`".repeat(longest.max(2) + 1)
}

fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

/// The explanation, a when/consequence table, the findings kept in its `also`, the suggested
/// action and its code; `inline` when the text is the comment on the finding's first anchor,
/// where the explanation and consequence are one paragraph instead.
pub(crate) fn details(out: &mut String, finding: &Finding, language: ReviewLanguage, inline: bool) {
    let l = language;
    revision_link_note(out, finding, l);
    if inline {
        let _ = writeln!(out, "{}", paragraph(finding));
    } else {
        table(out, finding, l);
    }

    also_and_action(out, finding, l, inline);
}

/// Renders a concise, sanitized explanation and reference to an earlier Sych suggestion when
/// `finding.revision_link` links this finding to earlier advice on the same PR (`#364`).
pub(crate) fn revision_link_note(out: &mut String, finding: &Finding, l: ReviewLanguage) {
    let Some(link) = finding
        .revision_link
        .as_ref()
        .filter(|x| x.relation.is_linked())
    else {
        return;
    };
    let heading = match link.relation {
        RevisionRelation::AdviceRegression => tr(
            l,
            "Regression from earlier suggestion",
            "Регрессия от предыдущего совета",
        ),
        RevisionRelation::AdviceRevision => tr(
            l,
            "Revises earlier suggestion",
            "Пересмотр предыдущего совета",
        ),
        RevisionRelation::NewOccurrenceElsewhere => tr(
            l,
            "New occurrence of earlier finding",
            "Новое проявление предыдущей находки",
        ),
        RevisionRelation::RepeatedOccurrence => tr(
            l,
            "Repeated from earlier revision",
            "Повторяется с предыдущей ревизии",
        ),
        RevisionRelation::Unrelated => return,
    };
    let mut prior_parts = Vec::new();
    if let Some(rev) = link.prior_review_revision {
        prior_parts.push(format!("rev {rev}"));
    }

    if let Some(title) = link.prior_title.as_deref().filter(|s| !s.trim().is_empty()) {
        prior_parts.push(format!("“{}”", prose(title)));
    }

    if let Some(url) = link
        .prior_comment_url
        .as_deref()
        .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
    {
        prior_parts.push(format!(
            "[{}]({url})",
            tr(l, "earlier comment", "предыдущий комментарий")
        ));
    } else if let Some(cid) = link.prior_comment_id.as_deref().filter(|s| !s.is_empty()) {
        prior_parts.push(format!("comment `{}`", prose(cid)));
    }

    let ref_suffix = if prior_parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", prior_parts.join(" · "))
    };
    let reason = prose(&link.reason);
    if reason.is_empty() {
        let _ = writeln!(out, "**{heading}{ref_suffix}.**\n");
    } else {
        let _ = writeln!(out, "**{heading}{ref_suffix}:** {reason}\n");
    }
}

/// The explanation followed by the consequence, each ended as a sentence; their case is kept,
/// as either may start with an identifier. An architecture finding's picture stays in the
/// summary: one paragraph has no room for a code block.
fn paragraph(finding: &Finding) -> String {
    let explanation = finding
        .explanation
        .split_once(PICTURE)
        .map_or(finding.explanation.as_str(), |(prose, _)| prose);
    [explanation, finding.consequence.as_str()]
        .into_iter()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| {
            let stop = if text.ends_with(['.', '!', '?']) {
                ""
            } else {
                "."
            };
            format!("{}{stop}", prose(text))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn table(out: &mut String, finding: &Finding, l: ReviewLanguage) {
    let _ = writeln!(out, "{}", prose(&finding.explanation));
    let when = prose(&finding.triggering_conditions.join("; "));
    let consequence = prose(&finding.consequence);
    let columns: Vec<_> = [
        (tr(l, "When", "Когда"), when.as_str()),
        (tr(l, "Consequence", "Последствие"), consequence.as_str()),
    ]
    .into_iter()
    .filter(|(_, text)| !text.is_empty())
    .collect();
    if !columns.is_empty() {
        let row = |f: &dyn Fn(&(&str, &str)) -> String| {
            columns.iter().map(f).collect::<Vec<_>>().join(" | ")
        };
        let _ = writeln!(
            out,
            "\n| {} |\n|{}|\n| {} |",
            row(&|c| c.0.to_owned()),
            vec!["---"; columns.len()].join("|"),
            row(&|c| cell(c.1))
        );
    }
}

fn also_and_action(out: &mut String, finding: &Finding, l: ReviewLanguage, inline: bool) {
    if !finding.also.is_empty() {
        let _ = writeln!(
            out,
            "\n**{}:**",
            tr(l, "Also on these lines", "Также на этих строках")
        );
        for also in &finding.also {
            let _ = write!(
                out,
                "- {} · {}: {}",
                badge(also.severity),
                category(l, also.category),
                prose(&also.title)
            );
            if !also.consequence.is_empty() {
                let _ = write!(out, " — {}", prose(&also.consequence));
            }

            out.push('\n');
        }
    }

    if !finding.suggested_action.is_empty() {
        let _ = writeln!(
            out,
            "\n**{}:** {}",
            tr(l, "Suggested", "Что сделать"),
            prose(&finding.suggested_action)
        );
    }

    if let Some(change) = &finding.suggested_change {
        let code = &change.code;
        let fence = fence(&change.replacement);
        // GitHub replaces exactly the commented lines with a `suggestion` block.
        let commented = finding.anchors.first().is_some_and(|a| {
            a.side == SourceSide::Head
                && (&a.path, a.start_line, a.end_line)
                    == (&code.path, code.start_line, code.end_line)
        });
        let (summary, info) = if inline && commented {
            (
                tr(l, "📝 Committable suggestion", "📝 Готовое исправление"),
                "suggestion",
            )
        } else {
            (tr(l, "📝 Suggested code", "📝 Предлагаемый код"), "")
        };
        // An empty block deletes the lines; one empty line would replace them with a blank.
        let lines = if change.replacement.is_empty() {
            String::new()
        } else {
            format!("{}\n", change.replacement)
        };
        let _ = writeln!(
            out,
            "\n<details open><summary>{summary}: <code>{}:{}-{}</code></summary>\n\n\
             {fence}{info}\n{lines}{fence}\n\n</details>",
            code.path.as_str(),
            code.start_line,
            code.end_line
        );
    }
}

/// One instruction for a coding agent: where, what is wrong, the fix and how to check it.
pub(crate) fn task(finding: &Finding, language: ReviewLanguage) -> String {
    let l = language;
    let mut out = match lines(finding) {
        Some(at) => format!("{} `{at}`: ", tr(l, "In", "В")),
        None => String::new(),
    };
    let _ = write!(out, "{}. {}", finding.title, finding.explanation);
    if let Some(link) = finding
        .revision_link
        .as_ref()
        .filter(|x| x.relation.is_linked())
    {
        let tag = link.relation.as_str();
        let rev = link
            .prior_review_revision
            .map(|r| format!(" (rev {r})"))
            .unwrap_or_default();
        let prior = link
            .prior_title
            .as_deref()
            .map(|t| format!(" \"{t}\""))
            .unwrap_or_default();
        let _ = write!(out, " Prior advice [{tag}{rev}{prior}]: {}", link.reason);
    }

    for (label, text) in [
        (tr(l, "Fix", "Исправить"), &finding.suggested_action),
        (tr(l, "Check", "Проверить"), &finding.validation_expectation),
    ] {
        if !text.is_empty() {
            let _ = write!(out, " {label}: {text}");
        }
    }
    for also in &finding.also {
        let _ = write!(
            out,
            " {}: {}. {}",
            tr(l, "Also on these lines", "Также на этих строках"),
            also.title,
            also.explanation
        );
    }
    out
}

/// A collapsed block with `tasks` for coding agents, asking to verify each one first.
pub(crate) fn agent_prompt(out: &mut String, summary: &str, tasks: &str, language: ReviewLanguage) {
    let text = format!(
        "{}\n\n{tasks}",
        tr(
            language,
            "Verify each finding against the current code; fix only those that still apply and \
             skip the rest with a short reason.",
            "Проверьте каждое замечание по текущему коду; исправьте только актуальные, остальные \
             пропустите с короткой причиной."
        )
    );
    let fence = fence(&text);
    let _ = writeln!(
        out,
        "\n<details><summary>🤖 {summary}</summary>\n\n{fence}text\n{text}\n{fence}\n\n</details>"
    );
}

/// The marker of an inline comment whose finding a later revision no longer reports.
pub const GONE_MARKER: &str = "<!-- sych:resolved -->";

/// The body of an inline comment whose finding the review of `head` no longer reports, its
/// `original` text folded below; the comment's marker stays, so it is found again.
pub fn gone_body(fingerprint: &str, head: &str, original: &str, l: ReviewLanguage) -> String {
    let original: Vec<&str> = original
        .lines()
        .filter(|line| !line.starts_with("<!-- sych:"))
        .collect();
    let mut out = format!(
        "<!-- sych:inline:{fingerprint} -->\n{GONE_MARKER}\n{} `{}`.\n",
        tr(
            l,
            "Sych no longer reports this finding at",
            "Sych больше не сообщает об этом замечании на",
        ),
        head.get(..12).unwrap_or(head),
    );
    let original = original.join("\n");
    if !original.trim().is_empty() {
        let _ = write!(
            out,
            "\n<details><summary>{}</summary>\n\n{}\n\n</details>\n",
            tr(l, "Original comment", "Исходный комментарий"),
            original.trim(),
        );
    }

    out
}

/// The body of an inline comment in `language`, a reviewer's note: priority and title, one
/// paragraph, the action, then the collapsed agent prompt; the marker finds it again.
pub fn inline_body(finding: &Finding, language: ReviewLanguage) -> String {
    let l = language;
    let rule = finding
        .rule_id
        .as_deref()
        .map(|r| format!(" · `{r}`"))
        .unwrap_or_default();
    let mut out = format!(
        "<!-- sych:inline:{} -->\n**[{}] {}**{rule}\n\n",
        finding.fingerprint,
        priority(finding.severity),
        prose(&finding.title)
    );
    details(&mut out, finding, l, true);
    agent_prompt(
        &mut out,
        tr(l, "Prompt for AI agents", "Промпт для AI-агента"),
        &task(finding, l),
        l,
    );
    out
}
