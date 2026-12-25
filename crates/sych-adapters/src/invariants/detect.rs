//! Domain detection (`state_transition`, `cache_consistency`, `idempotency`) for modified
//! production functions.

use sych_core::effects::EffectLedger;
use sych_core::invariants::{InvariantDomain, InvariantSettings};
use sych_core::{RepoPath, SyntaxFact, SyntaxKind};

use super::extract::{ExtractedItem, TypeDef};

pub(super) struct DetectInput<'a> {
    pub settings: &'a InvariantSettings,
    pub path: &'a RepoPath,
    pub base_text: Option<&'a str>,
    pub head_text: &'a str,
    pub base_fn: Option<&'a ExtractedItem>,
    pub head_fn: &'a ExtractedItem,
    pub head_syntax: &'a [&'a SyntaxFact],
    pub head_types: &'a [TypeDef],
    pub ledger: &'a EffectLedger,
}

pub(super) fn slice_lines(text: &str, start: u32, end: u32) -> String {
    text.lines()
        .skip(start.saturating_sub(1) as usize)
        .take(end.saturating_sub(start).saturating_add(1) as usize)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Detects which enabled invariant domains are touched by a modified function.
pub(super) fn detect_domains(input: &DetectInput<'_>) -> Vec<(InvariantDomain, String)> {
    let head_body = slice_lines(
        input.head_text,
        input.head_fn.fn_start,
        input.head_fn.fn_end,
    );
    let base_body = input
        .base_text
        .zip(input.base_fn)
        .map(|(text, b)| slice_lines(text, b.fn_start, b.fn_end))
        .unwrap_or_default();
    let combined = format!("{base_body}\n{head_body}");
    let lower = combined.to_ascii_lowercase();
    let mut found = Vec::new();

    if input
        .settings
        .domains
        .contains(&InvariantDomain::StateTransition)
        && let Some(detail) =
            detect_state_transition(&lower, &head_body, input.head_fn, input.head_types)
    {
        found.push((InvariantDomain::StateTransition, detail));
    }

    if input
        .settings
        .domains
        .contains(&InvariantDomain::CacheConsistency)
        && let Some(detail) = detect_cache_consistency(&lower, input.head_fn, input.head_syntax)
    {
        found.push((InvariantDomain::CacheConsistency, detail));
    }

    if input
        .settings
        .domains
        .contains(&InvariantDomain::Idempotency)
        && let Some(detail) = detect_idempotency(&lower, &head_body, input)
    {
        found.push((InvariantDomain::Idempotency, detail));
    }

    found
}

fn detect_state_transition(
    lower: &str,
    head_body: &str,
    head_fn: &ExtractedItem,
    head_types: &[TypeDef],
) -> Option<String> {
    let fn_lower = head_fn.symbol.to_ascii_lowercase();
    let state_cue = [
        "transition",
        "set_state",
        "set_status",
        "setstate",
        "setstatus",
        "can_transition",
        "is_terminal",
        "orderstatus",
        "orderstate",
        "jobstatus",
        "jobstate",
        ".status",
        ".state",
        "self.status",
        "self.state",
        "-> status",
        "status:",
        "state:",
    ]
    .iter()
    .copied()
    .find(|kw| lower.contains(kw) || fn_lower.contains(kw));
    let type_cue = head_types
        .iter()
        .find(|t| t.is_state_like && head_body.contains(&t.name))
        .map(|t| t.name.as_str());
    let has_control_or_assign = lower.contains("match ")
        || lower.contains("switch ")
        || lower.contains("if ")
        || lower.contains(" = ");
    match (state_cue, type_cue) {
        (Some(kw), Some(ty)) if has_control_or_assign => Some(format!(
            "changed state transition logic (`{kw}`) referencing `{ty}`"
        )),
        (Some(kw), None) if has_control_or_assign => {
            Some(format!("changed state/status transition logic (`{kw}`)"))
        }
        (None, Some(ty))
            if has_control_or_assign && (lower.contains("match ") || lower.contains("switch ")) =>
        {
            Some(format!("changed match/switch over state type `{ty}`"))
        }
        _ => None,
    }
}

fn detect_cache_consistency(
    lower: &str,
    head_fn: &ExtractedItem,
    head_syntax: &[&SyntaxFact],
) -> Option<String> {
    let has_react_mutation = head_syntax.iter().any(|f| {
        matches!(
            f.kind,
            SyntaxKind::MutationCall | SyntaxKind::InvalidationCall
        ) && f.code_ref.start_line >= head_fn.fn_start
            && f.code_ref.end_line <= head_fn.fn_end
    });
    if has_react_mutation {
        return Some("changed mutation/cache invalidation hook".into());
    }

    let cache_cue = [
        "invalidatequeries",
        "setquerydata",
        "removequeries",
        "resetqueries",
        "querykey",
        "revalidatetag",
        "revalidatepath",
        "invalidate_cache",
        "evict_cache",
        "cache.set",
        "cache.put",
        "cache.del",
        "cache.delete",
        "cache.evict",
        "cache.invalidate",
        "cache.clear",
        "cache.purge",
        "cache.insert",
        "cache.remove",
        "cache_key",
        "cachekey",
        "redis.",
        ".setex(",
        ".expire(",
    ]
    .iter()
    .copied()
    .find(|kw| lower.contains(kw));
    cache_cue.map(|kw| format!("changed cache/query consistency path (`{kw}`)"))
}

fn detect_idempotency(lower: &str, head_body: &str, input: &DetectInput<'_>) -> Option<String> {
    let dedup_cue = [
        "idempotency_key",
        "idempotency-key",
        "idempotencykey",
        "idempotent",
        "dedup",
        "dedupe",
        "already_processed",
        "processed_ids",
        "seen_ids",
        "on conflict",
        "upsert",
        "replay",
    ]
    .iter()
    .copied()
    .find(|kw| lower.contains(kw));
    if let Some(kw) = dedup_cue {
        return Some(format!("changed idempotency/deduplication path (`{kw}`)"));
    }

    let has_loop = lower.contains("loop") || lower.contains("while ") || lower.contains("for ");
    let has_retry_cue = [
        "retry",
        "retries",
        "attempt",
        "backoff",
        "max_attempts",
        "timeout",
    ]
    .iter()
    .any(|kw| lower.contains(kw));
    let has_side_effect_in_ledger = input.ledger.entries.iter().any(|e| {
        e.path == *input.path
            && e.head.iter().any(|r| {
                r.code_ref.start_line >= input.head_fn.fn_start
                    && r.code_ref.end_line <= input.head_fn.fn_end
            })
    });
    let has_call = !input.head_fn.callees.is_empty() || head_body.contains('.');
    if has_loop && has_retry_cue && (has_call || has_side_effect_in_ledger) {
        return Some("changed retry loop around side-effecting or external call".into());
    }

    None
}
