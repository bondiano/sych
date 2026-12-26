//! The one advisory summary of a change: what was reviewed, how complete, the
//! confirmed problems, the concrete unknowns, optional improvements and nits, cost and links.
//! A partial result never reads as "no problems".

use std::fmt::Write;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::body::{agent_prompt, badge, category, details, lines, task};
use super::prose::prose;
use super::{Placement, Planned, reason_text, tr};
use crate::kept_checks::{KeptCheckReplayResult, KeptCheckReplayStatus};
use crate::model::MODEL_QUOTA_EXHAUSTED;
use crate::{
    Candidate, Coverage, ExecutionOutcome, Finding, FindingCategory, FindingId, Lifecycle,
    ResultId, ReviewLanguage, ReviewResult, ReviewRouting, RunId, Severity, Sha256Digest,
    SourceSide,
};

mod lists;
mod parts;

use lists::{optional, unknowns};
pub use parts::{render_summary_parts, summary_part_gone};

/// What the summary needs besides the result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryContext<'a> {
    pub marker: &'a str,
    /// `owner/name` on GitHub; findings outside the inline comments link their code with it.
    pub repo: Option<&'a str>,
    pub head_sha: &'a str,
    pub base_sha: &'a str,
    /// Link to the run's page in the dashboard, when the server has a public base URL.
    pub result_url: Option<String>,
    pub duration_seconds: Option<i64>,
    /// Candidates the previous revision of the change left open: one this revision leaves open
    /// at the same code is listed apart, as asked before.
    pub earlier: &'a [Candidate],
}

/// GitHub refuses a comment over 65 536 characters; the summary stays below with room to spare.
const MAX_BODY: usize = 60_000;

/// How much of each section a summary shows when the full text would be over [`MAX_BODY`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Detail {
    Full,
    /// Headings only: a text with no later comments to continue in, the check run's.
    Brief,
    /// The first of several comments: the folded lists, improvements and the agent prompt go to
    /// the `more` later ones; `brief` drops the problems' details too when even that is over.
    First {
        more: usize,
        brief: bool,
    },
}

fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

fn quota_exhausted(result: &ReviewResult) -> bool {
    result
        .unresolved_questions
        .iter()
        .any(|q| q.starts_with(&format!("{MODEL_QUOTA_EXHAUSTED}:")))
}

/// Renders the summary of `result` with the inline plan of its revision, in the result's
/// language, as one text: headings only when the full one is over the limit. The check run
/// shows it; the comments use [`render_summary_parts`].
pub fn render_summary(result: &ReviewResult, plan: &[Planned], ctx: &SummaryContext<'_>) -> String {
    let full = render(result, plan, ctx, Detail::Full);
    if full.len() <= MAX_BODY {
        return full;
    }

    render(result, plan, ctx, Detail::Brief)
}

/// Immutable mapping from a 1-based displayed problem number in a published summary to its
/// underlying finding and run identifiers, persisted on `publication_operations.summary_items`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SummaryItemRef {
    pub index: u32,
    pub run_id: RunId,
    pub result_id: ResultId,
    pub finding_id: FindingId,
    pub fingerprint: Sha256Digest,
}

/// Returns the exact 1-based numbering mapping displayed by `render_summary` / `render_summary_parts`.
#[must_use]
pub fn summary_item_refs(result: &ReviewResult) -> Vec<SummaryItemRef> {
    problems(result)
        .into_iter()
        .enumerate()
        .map(|(i, f)| SummaryItemRef {
            index: u32::try_from(i + 1).unwrap_or(u32::MAX),
            run_id: result.run_id,
            result_id: result.result_id,
            finding_id: f.id,
            fingerprint: f.fingerprint.clone(),
        })
        .collect()
}

/// The open defects and rule violations as the summary numbers them, from 1: the plan's order,
/// severity then fingerprint, so the ones over the inline limit come last.
pub fn problems(result: &ReviewResult) -> Vec<&Finding> {
    let mut problems: Vec<&Finding> = result
        .findings
        .iter()
        .filter(|f| {
            f.lifecycle == Lifecycle::Open
                && matches!(
                    f.category,
                    FindingCategory::Defect | FindingCategory::RuleViolation
                )
        })
        .collect();
    problems.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then_with(|| a.fingerprint.cmp(&b.fingerprint))
    });
    problems
}

fn render(
    result: &ReviewResult,
    plan: &[Planned],
    ctx: &SummaryContext<'_>,
    detail: Detail,
) -> String {
    let l = result.language;
    let problems = problems(result);
    let mut out = String::new();
    header(&mut out, result, ctx, &problems);
    for (i, f) in problems.iter().enumerate() {
        problem(&mut out, result, plan, ctx, (i + 1, f), detail);
    }

    kept_checks_section(&mut out, &result.kept_check_results, l);

    if quota_exhausted(result) {
        let _ = writeln!(
            out,
            "\n<details><summary>{}</summary>\n",
            tr(
                l,
                "Incomplete checks and diagnostics",
                "Незавершённые проверки и диагностика"
            )
        );
        unknowns(&mut out, result, ctx.earlier, detail);
        out.push_str("\n</details>\n");
    } else {
        unknowns(&mut out, result, ctx.earlier, detail);
    }

    if let Detail::First { more: 1.., .. } = detail {
        let _ = writeln!(
            out,
            "\n_{}_",
            tr(
                l,
                "Continued in the next comments: the full summary is over GitHub's size limit.",
                "Продолжение в следующих комментариях: полная сводка больше лимита GitHub."
            )
        );
    }

    if detail == Detail::Full {
        optional(&mut out, result);
        if !problems.is_empty() {
            let l = result.language;
            let tasks: Vec<String> = problems
                .iter()
                .map(|f| format!("- {}", task(f, l)))
                .collect();
            agent_prompt(
                &mut out,
                tr(
                    l,
                    "Prompt for all findings for AI agents",
                    "Промпт для AI-агента по всем замечаниям",
                ),
                &tasks.join("\n"),
                l,
            );
        }
    }

    footer(&mut out, result, ctx);
    out
}

fn code_span(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| {
            if c.is_control()
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}')
            {
                ' '
            } else {
                c
            }
        })
        .collect();
    let longest = cleaned.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let ticks = "`".repeat(longest + 1);
    let pad = cleaned.starts_with('`')
        || cleaned.ends_with('`')
        || (cleaned.starts_with(' ') && cleaned.ends_with(' ') && !cleaned.trim().is_empty());
    if pad {
        format!("{ticks} {cleaned} {ticks}")
    } else {
        format!("{ticks}{cleaned}{ticks}")
    }
}

fn kept_checks_section(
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

fn header(
    out: &mut String,
    result: &ReviewResult,
    ctx: &SummaryContext<'_>,
    problems: &[&Finding],
) {
    let l = result.language;
    let _ = writeln!(out, "<!-- {} -->", ctx.marker);
    let _ = writeln!(out, "### {}\n", tr(l, "Sych review", "Ревью Sych"));
    let high = problems
        .iter()
        .filter(|f| f.severity >= Severity::High)
        .count();
    let complete = result.coverage == Coverage::CompleteForScope;
    let alert = if high > 0 {
        "CAUTION"
    } else if !problems.is_empty() || !complete {
        "WARNING"
    } else {
        "TIP"
    };
    let found = match (problems.len(), high) {
        (0, _) if complete => tr(
            l,
            "None confirmed in the reviewed scope.",
            "В проверенном объёме подтверждённых проблем нет.",
        )
        .to_owned(),
        (0, _) => tr(
            l,
            "None confirmed in what could be checked.",
            "В том, что удалось проверить, подтверждённых проблем нет.",
        )
        .to_owned(),
        (n, 0) => format!("{}: {n}.", tr(l, "Problems", "Проблемы")),
        (n, high) => format!(
            "{}: {n}, {high} {}.",
            tr(l, "Problems", "Проблемы"),
            tr(l, "high or critical", "high или critical")
        ),
    };
    let coverage = match result.coverage {
        Coverage::CompleteForScope => tr(
            l,
            "complete for the reviewed scope",
            "полное для проверенного объёма",
        ),
        Coverage::Partial => tr(
            l,
            "**partial** — the gaps below were not checked; this is not \"no problems\"",
            "**частичное** — пробелы ниже не проверены; это не «проблем нет»",
        ),
        Coverage::Unavailable => tr(
            l,
            "**unavailable** — no substantive review was possible",
            "**недоступно** — содержательное ревью было невозможно",
        ),
    };
    let _ = writeln!(
        out,
        "> [!{alert}]\n> **{found}** {}: {coverage}.",
        tr(l, "Coverage", "Покрытие")
    );
    if quota_exhausted(result) {
        let _ = writeln!(
            out,
            "> **{}** {}",
            tr(
                l,
                "Model usage limit reached.",
                "Исчерпан лимит использования моделей."
            ),
            tr(
                l,
                "The review could not finish. Increase the provider limit or top up your balance, then rerun the review.",
                "Ревью не удалось завершить. Увеличьте лимит у провайдера или пополните баланс, затем запустите ревью повторно."
            )
        );
    } else if result.execution_outcome == ExecutionOutcome::LimitReached {
        let _ = writeln!(
            out,
            "> {}",
            tr(
                l,
                "A budget or size limit stopped part of the review before it finished.",
                "Часть ревью остановил лимит бюджета или размера, не дав ей закончиться.",
            )
        );
    }

    if let Some(routing) = &result.routing {
        header_routing(out, l, routing);
    }
}

fn header_routing(out: &mut String, l: ReviewLanguage, routing: &ReviewRouting) {
    let mode_line = match routing.requested_mode {
        Some(requested) if requested != routing.selected_mode => format!(
            "{}: `{}` ({} `{}`) — {}",
            tr(l, "Mode", "Режим"),
            routing.selected_mode,
            tr(l, "from", "вместо"),
            requested,
            prose(&routing.reason)
        ),
        _ => format!(
            "{}: `{}` — {}",
            tr(l, "Mode", "Режим"),
            routing.selected_mode,
            prose(&routing.reason)
        ),
    };
    let _ = writeln!(out, "> {mode_line}");
    if !routing.skipped_checks.is_empty() {
        let checks: Vec<String> = routing
            .skipped_checks
            .iter()
            .map(|s| format!("{} ({})", code_span(&s.check), prose(&s.reason)))
            .collect();
        let _ = writeln!(
            out,
            "> {}: {}",
            tr(l, "Skipped checks", "Пропущенные проверки"),
            checks.join("; ")
        );
    }
}

/// A link GitHub renders as the code of the finding's first anchor, on the side it names.
fn permalink(finding: &Finding, ctx: &SummaryContext<'_>) -> Option<String> {
    let r = finding.anchors.first()?;
    let sha = match r.side {
        SourceSide::Head => ctx.head_sha,
        SourceSide::DiffBase => ctx.base_sha,
        SourceSide::TargetTip => return None,
    };
    let range = if r.start_line < r.end_line {
        format!("L{}-L{}", r.start_line, r.end_line)
    } else {
        format!("L{}", r.start_line)
    };
    Some(format!(
        "https://github.com/{}/blob/{sha}/{}#{range}",
        ctx.repo?,
        r.path.as_str()
    ))
}

fn problem(
    out: &mut String,
    result: &ReviewResult,
    plan: &[Planned],
    ctx: &SummaryContext<'_>,
    (n, f): (usize, &Finding),
    detail: Detail,
) {
    let l = result.language;
    let _ = writeln!(
        out,
        "\n#### {n}. {} · {}: {}\n",
        badge(f.severity),
        category(l, f.category),
        prose(&f.title)
    );
    let mut meta: Vec<String> = f.rule_id.iter().map(|r| format!("`{r}`")).collect();
    meta.extend(lines(f).map(|at| format!("`{at}`")));
    let fingerprint = f.fingerprint.to_string();
    let placement = plan
        .iter()
        .find(|p| p.fingerprint == fingerprint)
        .map(|p| &p.placement);
    let inline = matches!(placement, Some(Placement::Inline { .. }));
    meta.push(match placement {
        Some(Placement::Inline { .. }) => tr(l, "↳ shown inline", "↳ показано в коде").to_owned(),
        Some(Placement::Summary { reason }) => format!(
            "{}: {}",
            tr(l, "not inline", "не в коде"),
            reason_text(l, reason)
        ),
        None => tr(l, "not inline", "не в коде").to_owned(),
    });
    let _ = writeln!(out, "{}", meta.join(" · "));
    // The inline note is one short paragraph; the conditions it happens under stay here, in a
    // brief entry too.
    if inline && !f.triggering_conditions.is_empty() {
        let when = prose(&f.triggering_conditions.join("; "));
        let _ = writeln!(out, "\n{}: {when}", tr(l, "When", "Когда"));
    }

    if inline || matches!(detail, Detail::Brief | Detail::First { brief: true, .. }) {
        return;
    }

    if let Some(link) = permalink(f, ctx) {
        let _ = writeln!(out, "\n{link}");
    }

    out.push('\n');
    details(out, f, l, false);
}

fn footer(out: &mut String, result: &ReviewResult, ctx: &SummaryContext<'_>) {
    let l = result.language;
    let _ = write!(
        out,
        "\n---\n<sub>{} `{}` · {} `{}` · {} `{}` ({} {}) · {} `{:?}` · {} `{:?}`",
        tr(l, "Head", "Head"),
        short(ctx.head_sha),
        tr(l, "target", "target"),
        short(ctx.base_sha),
        tr(l, "result", "результат"),
        result.result_id,
        tr(l, "revision", "ревизия"),
        result.review_revision,
        tr(l, "recommendation", "рекомендация"),
        result.recommendation,
        tr(l, "execution", "выполнение"),
        result.execution_outcome
    );
    let profiles = &result.scope_manifest.requested_profiles;
    if !profiles.is_empty() {
        let _ = write!(
            out,
            " · {}: {}",
            tr(l, "profiles", "профили"),
            profiles.join(", ")
        );
    }

    if let Some(routing) = &result.routing {
        let _ = write!(
            out,
            " · {}: `{}`",
            tr(l, "mode", "режим"),
            routing.selected_mode
        );
    }

    let cost = result.usage_summary.cost.known.0;
    let _ = write!(
        out,
        "<br>\n{}: ${}.{:06} {}",
        tr(l, "Cost", "Стоимость"),
        cost / 1_000_000,
        cost % 1_000_000,
        tr(l, "known", "известная")
    );
    let unknown = result.usage_summary.cost.unknown_cost_attempts;
    if unknown > 0 {
        let _ = write!(
            out,
            " + {unknown} {}",
            tr(
                l,
                "attempts of unknown cost",
                "попыток неизвестной стоимости"
            )
        );
    }

    let _ = write!(
        out,
        " · {} {}",
        result.usage_summary.model_attempts,
        tr(l, "model attempts", "попыток модели")
    );
    if let Some(d) = ctx.duration_seconds {
        let _ = write!(out, " · {d} {}", tr(l, "s", "с"));
    }

    if let Some(url) = &ctx.result_url {
        let _ = write!(
            out,
            " · [{}]({url})",
            tr(l, "full result", "полный результат")
        );
    }

    let gate = if result.blocked_by.is_empty() {
        tr(
            l,
            "Advisory: Sych never approves, requests changes or gates merges.",
            "Рекомендательно: Sych никогда не одобряет, не запрашивает изменения и не блокирует \
             слияние.",
        )
    } else {
        tr(
            l,
            "Blocking: findings of rules `review.block_on` names fail the check run.",
            "Блокирует: замечания по правилам из `review.block_on` проваливают check run.",
        )
    };
    let _ = writeln!(out, "<br>\n{gate}</sub>");
}
