//! Markdown checklist and numbered criteria parser for `--requirements-file` (`#363`).

use crate::analysis::intent::strip_intent_controls;
use crate::{Redactor, neutralize_prose, sha256};

use super::{
    LineRange, MAX_REQUIREMENTS_CHARS, MAX_REQUIREMENTS_CRITERIA, MAX_REQUIREMENTS_FILE_BYTES,
    RequirementCriterion, RequirementsDocument,
};

#[derive(Debug, Clone)]
struct RawItem {
    start_line: u32,
    end_line: u32,
    text: String,
    explicit: bool,
}

/// Parses an operator-supplied Markdown requirements file into bounded, source-line-traceable
/// criteria (`REQ-1`, `REQ-2`, ...).
///
/// Security and determinism guarantees:
/// - Rejects inputs exceeding [`MAX_REQUIREMENTS_FILE_BYTES`].
/// - Strips control/bidi characters and redacts secrets on the full normalized document BEFORE
///   any truncation so secrets straddling a cutoff never leak.
/// - Computes `document_sha256` on the full normalized, redacted document BEFORE truncation so
///   any edit invalidates cached requirements checkpoints.
/// - Ignores fenced code blocks (` ``` ` / `~~~`).
/// - Prefers explicit Markdown checklists (`- [ ]`, `- [x]`, `* [ ]`, `+ [ ]`) and numbered
///   criteria (`1.`, `2)`); falls back to top-level bullets only when none are present.
///
/// # Errors
/// Returns an error if the file exceeds the size cap or contains no extractable criteria.
pub fn parse_requirements_markdown(
    source_label: &str,
    raw: &str,
    redactor: &Redactor,
) -> Result<RequirementsDocument, String> {
    if raw.len() > MAX_REQUIREMENTS_FILE_BYTES {
        return Err(format!(
            "requirements file `{source_label}` is {} bytes, exceeding the {MAX_REQUIREMENTS_FILE_BYTES}-byte limit",
            raw.len()
        ));
    }

    let normalized_newlines = raw.replace("\r\n", "\n").replace('\r', "\n");
    let stripped = strip_intent_controls(&normalized_newlines);
    let redacted = redactor.redact(&stripped);
    let document_sha256 = sha256(redacted.as_bytes());

    let extracted = extract_items(redacted.as_ref());
    let has_explicit = extracted.iter().any(|item| item.explicit);
    let chosen: Vec<RawItem> = if has_explicit {
        extracted.into_iter().filter(|item| item.explicit).collect()
    } else {
        extracted
    };

    if chosen.is_empty() {
        return Err(format!(
            "requirements file `{source_label}` contains no Markdown checklist or numbered acceptance criteria"
        ));
    }

    let total_criteria_found = chosen.len();
    let mut criteria = Vec::new();
    let mut used_chars = 0usize;
    let mut truncated_by_count = false;
    let mut truncated_by_chars = false;

    for (idx, item) in chosen.into_iter().enumerate() {
        if idx >= MAX_REQUIREMENTS_CRITERIA {
            truncated_by_count = true;
            break;
        }

        let item_chars = item.text.chars().count();
        if used_chars + item_chars > MAX_REQUIREMENTS_CHARS {
            truncated_by_chars = true;
            if criteria.is_empty() {
                let kept: String = item.text.chars().take(MAX_REQUIREMENTS_CHARS).collect();
                criteria.push(RequirementCriterion {
                    id: format!("REQ-{}", idx + 1),
                    source_lines: LineRange {
                        start: item.start_line,
                        end: item.end_line,
                    },
                    text: format!("{kept}…"),
                });
            }

            break;
        }

        used_chars += item_chars;
        criteria.push(RequirementCriterion {
            id: format!("REQ-{}", idx + 1),
            source_lines: LineRange {
                start: item.start_line,
                end: item.end_line,
            },
            text: item.text,
        });
    }

    let truncated = truncated_by_count || truncated_by_chars;
    let truncation_note = if truncated {
        let mut reasons = Vec::new();
        if truncated_by_count {
            reasons.push(format!(
                "criteria capped at {MAX_REQUIREMENTS_CRITERIA} of {total_criteria_found}"
            ));
        }

        if truncated_by_chars {
            reasons.push(format!(
                "criteria text capped at {MAX_REQUIREMENTS_CHARS} characters"
            ));
        }

        Some(reasons.join("; "))
    } else {
        None
    };

    Ok(RequirementsDocument {
        source_label: neutralize_prose(source_label),
        document_sha256,
        total_criteria_found,
        criteria,
        truncated,
        truncation_note,
    })
}

fn extract_items(text: &str) -> Vec<RawItem> {
    let mut items: Vec<RawItem> = Vec::new();
    let mut in_fence: Option<char> = None;

    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        let trimmed_start = raw_line.trim_start();
        if let Some(fence_ch) = fence_marker(trimmed_start) {
            match in_fence {
                Some(open) if open == fence_ch => in_fence = None,
                None => in_fence = Some(fence_ch),
                Some(_) => {}
            }
            continue;
        }

        if in_fence.is_some() {
            continue;
        }

        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        if let Some((explicit, body)) = parse_list_item(raw_line) {
            let clean = body.trim();
            if !clean.is_empty() {
                items.push(RawItem {
                    start_line: line_no,
                    end_line: line_no,
                    text: clean.to_owned(),
                    explicit,
                });
            }

            continue;
        }

        // Indented continuation line directly extending the previous list item.
        if (raw_line.starts_with("  ") || raw_line.starts_with('\t'))
            && let Some(prev) = items.last_mut()
            && prev.end_line + 1 == line_no
        {
            prev.end_line = line_no;
            prev.text.push(' ');
            prev.text.push_str(trimmed);
        }
    }

    items
}

fn fence_marker(trimmed_start: &str) -> Option<char> {
    if trimmed_start.starts_with("```") {
        Some('`')
    } else if trimmed_start.starts_with("~~~") {
        Some('~')
    } else {
        None
    }
}

/// Parses a Markdown checklist item (`explicit = true`), numbered criterion (`explicit = true`),
/// or plain bullet (`explicit = false`).
fn parse_list_item(raw_line: &str) -> Option<(bool, &str)> {
    let indent = raw_line.bytes().take_while(|b| *b == b' ').count();
    if indent > 2 || raw_line.starts_with('\t') {
        return None;
    }

    let rest = &raw_line[indent..];
    if let Some(after_bullet) = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))
        .or_else(|| rest.strip_prefix("+ "))
    {
        if let Some(after_box) = after_bullet
            .strip_prefix("[ ] ")
            .or_else(|| after_bullet.strip_prefix("[x] "))
            .or_else(|| after_bullet.strip_prefix("[X] "))
        {
            return Some((true, after_box));
        }

        return Some((false, after_bullet));
    }

    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0
        && let Some(after_digits) = rest.get(digits..)
        && let Some(after_sep) = after_digits
            .strip_prefix(". ")
            .or_else(|| after_digits.strip_prefix(") "))
    {
        return Some((true, after_sep));
    }

    None
}
