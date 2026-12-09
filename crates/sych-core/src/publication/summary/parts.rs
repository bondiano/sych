//! A summary over GitHub's comment limit, split across consecutive comments instead of cut: the
//! first keeps the header, the problems and the footer; the later ones carry the folded lists,
//! the improvements and the agent prompt.

use std::mem;

use super::super::body::{agent_prompt, task};
use super::super::{Planned, tr};
use super::lists::{Unknowns, optional_items};
use super::{Detail, MAX_BODY, SummaryContext, problems, render, short};
use crate::{ReviewLanguage, ReviewResult};

/// Room a later comment keeps for its own header and footer.
const PART_FRAME: usize = 1_000;

/// The summary of `result` as consecutive comments: one when it fits, byte for byte the full
/// summary; otherwise the first with the problems and the rest with the lists. Part `i` > 1
/// carries the marker `{ctx.marker}:{i}`.
pub fn render_summary_parts(
    result: &ReviewResult,
    plan: &[Planned],
    ctx: &SummaryContext<'_>,
) -> Vec<String> {
    let full = render(result, plan, ctx, Detail::Full);
    if full.len() <= MAX_BODY {
        return vec![full];
    }

    let rest = continuation(result, ctx);
    let more = rest.len();
    let detailed = render(result, plan, ctx, Detail::First { more, brief: false });
    let first = if detailed.len() <= MAX_BODY {
        detailed
    } else {
        render(result, plan, ctx, Detail::First { more, brief: true })
    };
    let n = more + 1;
    let mut parts = Vec::with_capacity(n);
    parts.push(first);
    parts.extend(
        rest.iter()
            .enumerate()
            .map(|(i, body)| frame(result, ctx, i + 2, n, body)),
    );
    parts
}

/// The body of a later comment the latest summary no longer needs.
pub fn summary_part_gone(marker: &str, language: ReviewLanguage) -> String {
    format!(
        "<!-- {marker} -->\n_{}_\n",
        tr(
            language,
            "This part of the Sych review summary is no longer used: the latest summary is shorter.",
            "Эта часть сводки Sych больше не используется: последняя сводка короче."
        )
    )
}

fn frame(
    result: &ReviewResult,
    ctx: &SummaryContext<'_>,
    i: usize,
    n: usize,
    body: &str,
) -> String {
    let l = result.language;
    format!(
        "<!-- {}:{i} -->\n### {} — {} {i}/{n}\n{body}\n---\n<sub>{} `{}` · {} `{}`</sub>\n",
        ctx.marker,
        tr(l, "Sych review", "Ревью Sych"),
        tr(l, "part", "часть"),
        tr(l, "Head", "Head"),
        short(ctx.head_sha),
        tr(l, "result", "результат"),
        result.result_id
    )
}

/// Fills later comments in order, each under the limit; a folded list cut between two comments
/// is reopened in the next one.
struct Packer {
    parts: Vec<String>,
    current: String,
    budget: usize,
}

const CLOSE: &str = "\n</details>\n";

impl Packer {
    fn flush(&mut self) {
        if !self.current.is_empty() {
            self.parts.push(mem::take(&mut self.current));
        }
    }

    fn list(&mut self, title: &str, items: &[String], continued: &str) {
        let head = |suffix: &str| format!("\n<details><summary>{title}{suffix}</summary>\n\n");
        // One entry is cut only when it cannot fit a comment of its own, under its list's head.
        let room = self.budget - head(continued).len() - CLOSE.len();
        let mut open = false;
        for item in items {
            let line = clip(&format!("- {item}\n"), room);
            if open && self.current.len() + line.len() + CLOSE.len() > self.budget {
                self.current.push_str(CLOSE);
                self.flush();
                open = false;
            }

            if !open {
                let suffix = if self.current.is_empty() && !self.parts.is_empty() {
                    continued
                } else {
                    ""
                };
                let head = head(suffix);
                if self.current.len() + head.len() + line.len() + CLOSE.len() > self.budget {
                    self.flush();
                }

                self.current.push_str(&head);
                open = true;
            }

            self.current.push_str(&line);
        }

        if open {
            self.current.push_str(CLOSE);
        }
    }

    /// A block that is never cut: skipped when it cannot fit one comment on its own.
    fn block(&mut self, text: &str) {
        if text.len() > self.budget {
            return;
        }

        if self.current.len() + text.len() > self.budget {
            self.flush();
        }

        self.current.push_str(text);
    }
}

/// `text` cut to at most `max` bytes at a character boundary; the walk back ends at 0, which
/// is always one.
fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }

    let mut end = max.saturating_sub(4);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…\n", &text[..end])
}

/// The bodies of the later comments, without their frame.
fn continuation(result: &ReviewResult, ctx: &SummaryContext<'_>) -> Vec<String> {
    let l = result.language;
    let continued = tr(l, " — continued", " — продолжение");
    let mut packer = Packer {
        parts: Vec::new(),
        current: String::new(),
        budget: MAX_BODY - PART_FRAME,
    };
    let unknowns = Unknowns::of(result, ctx.earlier);
    for (items, title) in unknowns.folded(l) {
        packer.list(&format!("{title} ({})", items.len()), items, continued);
    }

    let (optional, title) = optional_items(result);
    packer.list(&title, &optional, continued);
    let problems = problems(result);
    if !problems.is_empty() {
        let tasks: Vec<String> = problems
            .iter()
            .map(|f| format!("- {}", task(f, l)))
            .collect();
        let mut prompt = String::new();
        agent_prompt(
            &mut prompt,
            tr(
                l,
                "Prompt for all findings for AI agents",
                "Промпт для AI-агента по всем замечаниям",
            ),
            &tasks.join("\n"),
            l,
        );
        packer.block(&prompt);
    }

    packer.flush();
    packer.parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_cuts_at_a_character_boundary() {
        assert_eq!(clip("- short\n", 100), "- short\n");
        let cut = clip(&format!("- {}\n", "я".repeat(100)), 51);
        assert!(cut.len() <= 51 && cut.ends_with("…\n"), "{cut}");
    }
}
