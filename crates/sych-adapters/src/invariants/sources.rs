//! Source-backed invariant evidence extraction (`BaseFunction`, `StateDefinition`,
//! `DocContract`, `SiblingOperation`, `CalleeContract`) for triggered invariant cases.

use sych_core::invariants::{
    InvariantDomain, InvariantSettings, InvariantSourceKind, InvariantSourceRef,
};
use sych_core::{
    BackendStatus, CodeRef, Language, PathClass, RepoPath, SemanticFacts, SnapshotReader,
    SourceSide, classify, is_secret_path,
};

use super::detect::slice_lines;
use super::extract::{ExtractedItem, ParsedFile};
use super::span::{SpanWindow, bounded_ref, expand_hit};
use crate::git::LocalSnapshot;

pub(super) struct SourceCollectInput<'a> {
    pub snapshot: &'a LocalSnapshot,
    pub settings: &'a InvariantSettings,
    pub semantic: &'a [SemanticFacts],
    pub domain: InvariantDomain,
    pub language: Language,
    pub old_path: Option<&'a RepoPath>,
    pub new_path: &'a RepoPath,
    pub base_text: Option<&'a str>,
    pub head_text: &'a str,
    pub base_parsed: Option<&'a ParsedFile>,
    pub head_parsed: &'a ParsedFile,
    pub base_fn: Option<&'a ExtractedItem>,
    pub head_fn: &'a ExtractedItem,
    pub base_function: Option<&'a CodeRef>,
}

/// Collects bounded source-backed invariant references for one triggered case.
pub(super) fn collect_sources(
    src: &SourceCollectInput<'_>,
    limitations: &mut Vec<String>,
) -> Vec<InvariantSourceRef> {
    let max_sources = usize::try_from(src.settings.max_sources_per_case).unwrap_or(usize::MAX);
    let max_lines = src.settings.max_span_lines;
    let mut out = Vec::new();

    if let Some(base_ref) = src.base_function {
        push_source(
            &mut out,
            max_sources,
            InvariantSourceRef {
                kind: InvariantSourceKind::BaseFunction,
                code_ref: base_ref.clone(),
                summary: format!("DIFF_BASE implementation of `{}`", src.head_fn.symbol),
            },
        );
    }

    if let (Some(old_path), Some(base_fn)) = (src.old_path, src.base_fn)
        && let Some((ds, de)) = base_fn.doc_span
    {
        let label = format!("BASE doc contract of `{}`", base_fn.symbol);
        if let Some(r) = bounded_ref(
            src.snapshot,
            SpanWindow {
                side: SourceSide::DiffBase,
                path: old_path,
                start: ds,
                end: de,
                max_lines,
                label: &label,
            },
            limitations,
        ) {
            push_source(
                &mut out,
                max_sources,
                InvariantSourceRef {
                    kind: InvariantSourceKind::DocContract,
                    code_ref: r,
                    summary: format!("DIFF_BASE doc comment on `{}`", base_fn.symbol),
                },
            );
        }
    }

    if let Some((ds, de)) = src.head_fn.doc_span {
        let label = format!("HEAD doc contract of `{}`", src.head_fn.symbol);
        if let Some(r) = bounded_ref(
            src.snapshot,
            SpanWindow {
                side: SourceSide::Head,
                path: src.new_path,
                start: ds,
                end: de,
                max_lines,
                label: &label,
            },
            limitations,
        ) {
            push_source(
                &mut out,
                max_sources,
                InvariantSourceRef {
                    kind: InvariantSourceKind::DocContract,
                    code_ref: r,
                    summary: format!("HEAD doc comment on `{}`", src.head_fn.symbol),
                },
            );
        }
    }

    match src.domain {
        InvariantDomain::StateTransition => {
            collect_state_sources(src, max_sources, max_lines, &mut out, limitations);
        }
        InvariantDomain::CacheConsistency => {
            collect_cache_sources(src, max_sources, max_lines, &mut out, limitations);
        }
        InvariantDomain::Idempotency => {
            collect_callee_contracts(src, max_sources, max_lines, &mut out, limitations);
        }
    }

    out
}

fn collect_state_sources(
    src: &SourceCollectInput<'_>,
    max_sources: usize,
    max_lines: u32,
    out: &mut Vec<InvariantSourceRef>,
    limitations: &mut Vec<String>,
) {
    for ty in src.head_parsed.types.iter().filter(|t| t.is_state_like) {
        let label = format!("state definition `{}`", ty.name);
        if let Some(r) = bounded_ref(
            src.snapshot,
            SpanWindow {
                side: SourceSide::Head,
                path: src.new_path,
                start: ty.start,
                end: ty.end,
                max_lines,
                label: &label,
            },
            limitations,
        ) {
            push_source(
                out,
                max_sources,
                InvariantSourceRef {
                    kind: InvariantSourceKind::StateDefinition,
                    code_ref: r,
                    summary: format!("state/status definition `{}`", ty.name),
                },
            );
        }
    }

    for sibling in &src.head_parsed.functions {
        if sibling.symbol == src.head_fn.symbol || sibling.is_test {
            continue;
        }

        let body =
            slice_lines(src.head_text, sibling.fn_start, sibling.fn_end).to_ascii_lowercase();
        let label = format!("sibling state operation `{}`", sibling.symbol);
        if (body.contains(".status") || body.contains(".state") || body.contains("transition"))
            && let Some(r) = bounded_ref(
                src.snapshot,
                SpanWindow {
                    side: SourceSide::Head,
                    path: src.new_path,
                    start: sibling.fn_start,
                    end: sibling.fn_end,
                    max_lines,
                    label: &label,
                },
                limitations,
            )
        {
            push_source(
                out,
                max_sources,
                InvariantSourceRef {
                    kind: InvariantSourceKind::SiblingOperation,
                    code_ref: r,
                    summary: format!("sibling state operation `{}`", sibling.symbol),
                },
            );
        }
    }
}

fn collect_cache_sources(
    src: &SourceCollectInput<'_>,
    max_sources: usize,
    max_lines: u32,
    out: &mut Vec<InvariantSourceRef>,
    limitations: &mut Vec<String>,
) {
    for sibling in &src.head_parsed.functions {
        if sibling.symbol == src.head_fn.symbol || sibling.is_test {
            continue;
        }

        let body =
            slice_lines(src.head_text, sibling.fn_start, sibling.fn_end).to_ascii_lowercase();
        let label = format!("sibling cache operation `{}`", sibling.symbol);
        if (body.contains("cache")
            || body.contains("querykey")
            || body.contains("invalidate")
            || body.contains("redis"))
            && let Some(r) = bounded_ref(
                src.snapshot,
                SpanWindow {
                    side: SourceSide::Head,
                    path: src.new_path,
                    start: sibling.fn_start,
                    end: sibling.fn_end,
                    max_lines,
                    label: &label,
                },
                limitations,
            )
        {
            push_source(
                out,
                max_sources,
                InvariantSourceRef {
                    kind: InvariantSourceKind::SiblingOperation,
                    code_ref: r,
                    summary: format!("sibling cache/query operation `{}`", sibling.symbol),
                },
            );
        }
    }

    let head_body = slice_lines(src.head_text, src.head_fn.fn_start, src.head_fn.fn_end);
    let base_body = src
        .base_text
        .zip(src.base_fn)
        .map(|(text, b)| slice_lines(text, b.fn_start, b.fn_end))
        .unwrap_or_default();
    for key in extract_key_literals(&format!("{base_body}\n{head_body}")) {
        if out.len() >= max_sources {
            break;
        }

        let hits = src
            .snapshot
            .search(SourceSide::Head, &key, &[], 6)
            .unwrap_or_default();
        for hit in hits {
            if out.len() >= max_sources {
                break;
            }

            if &hit.path == src.new_path
                || is_secret_path(hit.path.as_str())
                || classify(hit.path.as_str(), false) == PathClass::Test
            {
                continue;
            }

            if let Some(r) = expand_hit(src.snapshot, &hit, 4, 4, max_lines) {
                push_source(
                    out,
                    max_sources,
                    InvariantSourceRef {
                        kind: InvariantSourceKind::SiblingOperation,
                        code_ref: r,
                        summary: format!("cross-file cache/query key `{key}` usage"),
                    },
                );
            }
        }
    }
}

fn collect_callee_contracts(
    src: &SourceCollectInput<'_>,
    max_sources: usize,
    max_lines: u32,
    out: &mut Vec<InvariantSourceRef>,
    limitations: &mut Vec<String>,
) {
    collect_lsp_callees(src, max_sources, max_lines, out);
    collect_searched_callees(src, max_sources, max_lines, out);
    collect_sibling_idempotency(src, max_sources, max_lines, out, limitations);
}

fn collect_lsp_callees(
    src: &SourceCollectInput<'_>,
    max_sources: usize,
    max_lines: u32,
    out: &mut Vec<InvariantSourceRef>,
) {
    let Some(facts) = src.semantic.iter().find(|f| {
        f.side == SourceSide::Head
            && f.status == BackendStatus::Ready
            && f.query_scope.iter().any(|p| p == src.new_path.as_str())
    }) else {
        return;
    };
    let Some(sym) = facts.symbols.iter().find(|s| {
        &s.definition.path == src.new_path
            && s.definition.start_line <= src.head_fn.fn_end
            && src.head_fn.fn_start <= s.definition.end_line
    }) else {
        return;
    };
    for callee_ref in &sym.callees.refs {
        if out.len() >= max_sources {
            break;
        }

        if &callee_ref.path == src.new_path
            && callee_ref.start_line >= src.head_fn.fn_start
            && callee_ref.end_line <= src.head_fn.fn_end
        {
            continue;
        }

        if let Some(r) = expand_hit(src.snapshot, callee_ref, 3, 12, max_lines) {
            push_source(
                out,
                max_sources,
                InvariantSourceRef {
                    kind: InvariantSourceKind::CalleeContract,
                    code_ref: r,
                    summary: format!("LSP callee definition invoked by `{}`", src.head_fn.symbol),
                },
            );
        }
    }
}

fn collect_searched_callees(
    src: &SourceCollectInput<'_>,
    max_sources: usize,
    max_lines: u32,
    out: &mut Vec<InvariantSourceRef>,
) {
    let hidden = src.snapshot.manifest.hidden_paths();
    let skip = [
        "len", "push", "clone", "into", "from", "format", "new", "ok", "err", "some", "none",
    ];
    for callee in &src.head_fn.callees {
        if out.len() >= max_sources {
            break;
        }

        if callee.len() < 3 || skip.contains(&callee.to_ascii_lowercase().as_str()) {
            continue;
        }

        for pat in def_patterns(src.language, callee) {
            let hits = src
                .snapshot
                .search(SourceSide::Head, &pat, &[], 4)
                .unwrap_or_default();
            for hit in hits {
                if out.len() >= max_sources {
                    break;
                }

                if is_secret_path(hit.path.as_str())
                    || hidden.contains(&hit.path)
                    || classify(hit.path.as_str(), false) == PathClass::Test
                {
                    continue;
                }

                if &hit.path == src.new_path
                    && (src.head_fn.fn_start..=src.head_fn.fn_end).contains(&hit.start_line)
                {
                    continue;
                }

                if let Some(r) = expand_hit(src.snapshot, &hit, 4, 14, max_lines) {
                    push_source(
                        out,
                        max_sources,
                        InvariantSourceRef {
                            kind: InvariantSourceKind::CalleeContract,
                            code_ref: r,
                            summary: format!("callee `{callee}` definition and doc contract"),
                        },
                    );
                }
            }
        }
    }
}

fn collect_sibling_idempotency(
    src: &SourceCollectInput<'_>,
    max_sources: usize,
    max_lines: u32,
    out: &mut Vec<InvariantSourceRef>,
    limitations: &mut Vec<String>,
) {
    let _ = src.base_parsed;
    for sibling in &src.head_parsed.functions {
        if out.len() >= max_sources {
            break;
        }

        if sibling.symbol == src.head_fn.symbol || sibling.is_test {
            continue;
        }

        let body =
            slice_lines(src.head_text, sibling.fn_start, sibling.fn_end).to_ascii_lowercase();
        let label = format!("sibling idempotency helper `{}`", sibling.symbol);
        if (body.contains("idempotency") || body.contains("dedup"))
            && let Some(r) = bounded_ref(
                src.snapshot,
                SpanWindow {
                    side: SourceSide::Head,
                    path: src.new_path,
                    start: sibling.fn_start,
                    end: sibling.fn_end,
                    max_lines,
                    label: &label,
                },
                limitations,
            )
        {
            push_source(
                out,
                max_sources,
                InvariantSourceRef {
                    kind: InvariantSourceKind::SiblingOperation,
                    code_ref: r,
                    summary: format!("sibling idempotency operation `{}`", sibling.symbol),
                },
            );
        }
    }
}

fn def_patterns(language: Language, callee: &str) -> Vec<String> {
    match language {
        Language::Rust => vec![format!("fn {callee}("), format!("fn {callee}<")],
        Language::Typescript => vec![
            format!("function {callee}("),
            format!("{callee}("),
            format!("const {callee} ="),
        ],
        Language::Go => vec![format!("func {callee}("), format!(") {callee}(")],
        Language::Python => vec![format!("def {callee}(")],
    }
}

/// Extracts short quoted or template-prefix key literals (e.g. `'orders'`, `` `catalog-items:${id}` ``)
/// for bounded cross-file cache/query sibling lookup.
fn extract_key_literals(text: &str) -> Vec<String> {
    let mut keys = Vec::new();
    for quote in ['\'', '"', '`'] {
        let mut rest = text;
        while let Some((_, after_open)) = rest.split_once(quote) {
            let Some((lit, after_close)) = after_open.split_once(quote) else {
                break;
            };
            rest = after_close;
            let raw = if quote == '`' {
                lit.split("${").next().unwrap_or(lit)
            } else {
                lit
            };
            let trimmed = raw.trim();
            if (3..=40).contains(&trimmed.len())
                && !trimmed.contains(' ')
                && !trimmed.contains('\n')
                && !trimmed.starts_with('/')
                && trimmed
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ':' | '.'))
                && !keys.iter().any(|k| k == trimmed)
            {
                keys.push(trimmed.to_owned());
                if keys.len() >= 4 {
                    return keys;
                }
            }
        }
    }
    keys
}

fn push_source(out: &mut Vec<InvariantSourceRef>, max: usize, item: InvariantSourceRef) {
    if out.len() >= max {
        return;
    }

    let dup = out.iter().any(|existing| {
        existing.code_ref.side == item.code_ref.side
            && existing.code_ref.path == item.code_ref.path
            && existing.code_ref.start_line <= item.code_ref.end_line
            && item.code_ref.start_line <= existing.code_ref.end_line
    });
    if !dup {
        out.push(item);
    }
}
