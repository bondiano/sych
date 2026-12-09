//! The summary's lists after the problems: the concrete unknowns and the optional improvements.

use std::fmt::Write;

use super::super::body::{category, lines};
use super::super::prose::prose;
use super::super::tr;
use super::Detail;
use crate::{
    Candidate, CodeRef, FindingCategory, GENERATED_IN_CHANGE, ObligationStatus, ReviewLanguage,
    ReviewResult,
};

/// Whether two candidates point at the same code: same side and path, overlapping lines or the
/// same lines' content.
fn same_code(a: &Candidate, b: &Candidate) -> bool {
    let near = |x: &CodeRef, y: &CodeRef| {
        x.side == y.side
            && x.path == y.path
            && (x.content_sha256 == y.content_sha256
                || (x.start_line <= y.end_line && y.start_line <= x.end_line))
    };
    a.anchors
        .iter()
        .any(|x| b.anchors.iter().any(|y| near(x, y)))
}

/// The open questions this revision asks again at code the previous one left open, and the rest.
fn repeated(result: &ReviewResult, earlier: &[Candidate]) -> (Vec<String>, Vec<String>) {
    let asked: Vec<String> = result
        .unresolved_candidates
        .iter()
        .filter(|c| earlier.iter().any(|e| same_code(c, e)))
        .map(Candidate::open_question)
        .collect();
    result
        .unresolved_questions
        .iter()
        .cloned()
        .partition(|q| asked.contains(q))
}

/// Paths the change's own marker kept from the reviewer.
fn hidden_paths(result: &ReviewResult) -> Vec<String> {
    let l = result.language;
    // Only the change's own marker kept these from the reviewer: a reader must look at them.
    result
        .excluded_or_unreviewed
        .iter()
        .filter(|g| g.reason == GENERATED_IN_CHANGE)
        .map(|g| {
            format!(
                "{} `{}` — {}",
                tr(l, "**hidden by this change**", "**скрыт этим изменением**"),
                g.path,
                tr(
                    l,
                    "its own content marks it generated; the reviewer did not see it, check it by hand",
                    "его собственное содержимое объявляет его сгенерированным; ревьюер его не видел, проверьте вручную"
                )
            )
        })
        .collect()
}

/// The unknown and missing checks of a result, each entry one rendered line.
pub(super) struct Unknowns {
    hidden: Vec<String>,
    required: Vec<String>,
    pub(super) other: Vec<String>,
    pub(super) again: Vec<String>,
}

impl Unknowns {
    pub(super) fn of(result: &ReviewResult, earlier: &[Candidate]) -> Self {
        let l = result.language;
        let (required, other): (Vec<_>, Vec<_>) = result
            .obligations
            .iter()
            .filter_map(|o| match &o.status {
                ObligationStatus::Unknown {
                    reason_code,
                    next_evidence_needed,
                } => Some((
                    o.required,
                    format!(
                        "{}`{}` {} — {reason_code}; {}: {}",
                        if o.required {
                            tr(l, "**required** ", "**обязательное** ")
                        } else {
                            ""
                        },
                        o.rule_id,
                        prose(&o.question),
                        tr(l, "needs", "нужно"),
                        prose(next_evidence_needed)
                    ),
                )),
                _ => None,
            })
            .partition(|(required, _)| *required);
        // Open questions are model text.
        let (again, fresh) = repeated(result, earlier);
        Self {
            hidden: hidden_paths(result),
            required: required.into_iter().map(|(_, text)| text).collect(),
            other: other
                .into_iter()
                .map(|(_, text)| text)
                .chain(fresh.iter().map(|q| prose(q)))
                .collect(),
            again: again.iter().map(|q| prose(q)).collect(),
        }
    }

    /// The two folded lists, with their titles: the ones a summary over the limit moves to its
    /// later comments.
    pub(super) fn folded(&self, l: ReviewLanguage) -> [(&[String], &'static str); 2] {
        [
            (
                &self.other,
                tr(
                    l,
                    "Other checks and open questions",
                    "Прочие проверки и открытые вопросы",
                ),
            ),
            (
                &self.again,
                tr(
                    l,
                    "Still open from the previous revision, at the same code",
                    "Остались открытыми с прошлой ревизии, на том же коде",
                ),
            ),
        ]
    }
}

pub(super) fn unknowns(
    out: &mut String,
    result: &ReviewResult,
    earlier: &[Candidate],
    detail: Detail,
) {
    let l = result.language;
    let u = Unknowns::of(result, earlier);
    let (hidden, required, other, again) = (&u.hidden, &u.required, &u.other, &u.again);
    if hidden.is_empty() && required.is_empty() && other.is_empty() && again.is_empty() {
        return;
    }

    let _ = writeln!(
        out,
        "\n#### {} ({})\n",
        tr(
            l,
            "Unknown and missing checks",
            "Неизвестное и непроверенное"
        ),
        hidden.len() + required.len() + other.len() + again.len()
    );
    for entry in hidden.iter().chain(required) {
        let _ = writeln!(out, "- {entry}");
    }

    if other.is_empty() && again.is_empty() {
        return;
    }

    let note = match detail {
        Detail::Full => None,
        Detail::Brief => Some(tr(
            l,
            "more not shown: the full summary is over GitHub's size limit",
            "не показано: полная сводка больше лимита GitHub",
        )),
        Detail::First { .. } => Some(tr(
            l,
            "more in the next comments: the full summary is over GitHub's size limit",
            "в следующих комментариях: полная сводка больше лимита GitHub",
        )),
    };
    if let Some(note) = note {
        let _ = writeln!(out, "\n_{} {note}._", other.len() + again.len());
        return;
    }

    for (items, title) in u.folded(l) {
        if items.is_empty() {
            continue;
        }

        let _ = writeln!(
            out,
            "\n<details><summary>{title} ({})</summary>\n",
            items.len()
        );
        for entry in items {
            let _ = writeln!(out, "- {entry}");
        }

        let _ = writeln!(out, "\n</details>");
    }
}

/// The improvements and nitpicks, one line each, and the title of their folded list.
pub(super) fn optional_items(result: &ReviewResult) -> (Vec<String>, String) {
    let l = result.language;
    let items: Vec<String> = result
        .findings
        .iter()
        .filter(|f| {
            matches!(
                f.category,
                FindingCategory::Improvement | FindingCategory::Nit
            )
        })
        .map(|f| {
            let basis = f
                .rule_id
                .as_deref()
                .unwrap_or_else(|| tr(l, "preference", "предпочтение"));
            let at = lines(f).map(|at| format!(" (`{at}`)")).unwrap_or_default();
            format!(
                "{} · {basis}: {}{at}",
                category(l, f.category),
                prose(&f.title)
            )
        })
        .collect();
    let title = format!(
        "{} ({}) — {}",
        tr(l, "Improvements and nitpicks", "Улучшения и мелочи"),
        items.len(),
        tr(l, "optional", "необязательно")
    );
    (items, title)
}

pub(super) fn optional(out: &mut String, result: &ReviewResult) {
    let (items, title) = optional_items(result);
    if !items.is_empty() {
        let _ = writeln!(out, "\n<details><summary>{title}</summary>\n");
        for item in &items {
            let _ = writeln!(out, "- {item}");
        }
        let _ = writeln!(out, "\n</details>");
    }
}
