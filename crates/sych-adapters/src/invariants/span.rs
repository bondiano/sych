//! Bounded snapshot span helpers shared across business-invariant collector submodules.

use sych_core::{CodeRef, ReadError, RepoPath, SourceSide};

use crate::git::LocalSnapshot;

#[derive(Clone, Copy)]
pub(super) struct SpanWindow<'a> {
    pub side: SourceSide,
    pub path: &'a RepoPath,
    pub start: u32,
    pub end: u32,
    pub max_lines: u32,
    pub label: &'a str,
}

pub(super) fn bounded_ref(
    snapshot: &LocalSnapshot,
    window: SpanWindow<'_>,
    limitations: &mut Vec<String>,
) -> Option<CodeRef> {
    let clamped_end =
        if window.end.saturating_sub(window.start).saturating_add(1) > window.max_lines {
            limitations.push(format!(
                "{} ({}:{}-{}) truncated to invariants.max_span_lines ({})",
                window.label, window.path, window.start, window.end, window.max_lines
            ));
            window
                .start
                .saturating_add(window.max_lines.saturating_sub(1))
        } else {
            window.end
        };
    match snapshot.code_ref(window.side, window.path, window.start, clamped_end) {
        Ok(r) => Some(r),
        Err(ReadError::LineRange { line_count, .. }) if line_count >= window.start => snapshot
            .code_ref(
                window.side,
                window.path,
                window.start,
                clamped_end.min(line_count),
            )
            .ok(),
        Err(err) => {
            limitations.push(format!(
                "{} ({}:{}-{clamped_end}) unreadable: {err}",
                window.label, window.path, window.start
            ));
            None
        }
    }
}

/// Expands a single-line hit by `(before, after)` lines within `max_lines`, clamping cleanly at
/// file boundaries when the file has fewer lines than `hit.end_line + after`.
pub(super) fn expand_hit(
    snapshot: &LocalSnapshot,
    hit: &CodeRef,
    before: u32,
    after: u32,
    max_lines: u32,
) -> Option<CodeRef> {
    let start = hit.start_line.saturating_sub(before).max(1);
    let end = hit
        .end_line
        .saturating_add(after)
        .min(start.saturating_add(max_lines.saturating_sub(1)));
    match snapshot.code_ref(hit.side, &hit.path, start, end) {
        Ok(r) => Some(r),
        Err(ReadError::LineRange { line_count, .. }) if line_count >= hit.end_line => snapshot
            .code_ref(hit.side, &hit.path, start, end.min(line_count))
            .ok(),
        Err(_) => Some(hit.clone()),
    }
}
