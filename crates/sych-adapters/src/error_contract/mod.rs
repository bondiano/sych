//! Bounded error-handling contract collector: matches modified Rust, TypeScript/JS and Python
//! error-handling/fallback changes against BASE enclosing functions, BASE/HEAD docs and callers,
//! keeping lint status, CI status and contract evidence strictly separate.

mod callers;
mod channels;
mod extract;

use sych_core::error_contract::{
    DocContract, ErrorContractCase, ErrorContractFacts, ErrorContractSettings, ErrorTrigger,
    default_error_path_test,
};
use sych_core::{
    CiFacts, CodeRef, FileChange, FileSide, Language, LintFacts, PathClass, RepoPath,
    SchemaVersion, SemanticFacts, SourceSide, SyntaxFact, SyntaxFacts, SyntaxKind, classify,
    source_language,
};

use crate::git::LocalSnapshot;
use callers::{CallerQuery, resolve};
use channels::{summarize_ci, summarize_lint};
use extract::{FunctionInfo, functions};

const TRIGGER_KINDS: &[SyntaxKind] = &[
    SyntaxKind::SwallowedException,
    SyntaxKind::ErrorFallback,
    SyntaxKind::DiscardedResult,
    SyntaxKind::NoOpRethrow,
    SyntaxKind::Unwrap,
];

struct CollectCtx<'a> {
    snapshot: &'a LocalSnapshot,
    settings: &'a ErrorContractSettings,
    syntax: &'a [SyntaxFacts],
    semantic: &'a [SemanticFacts],
    max_functions: usize,
    max_callers: usize,
    cases: Vec<ErrorContractCase>,
    truncated_functions: u32,
    limitations: Vec<String>,
    triggered_files: Vec<(&'a FileChange, RepoPath)>,
}

/// Collects bounded error-handling contract facts for modified non-test Rust/TS/Python functions.
/// Returns `None` when disabled or when no error-handling/fallback change triggered.
pub fn collect(
    snapshot: &LocalSnapshot,
    settings: &ErrorContractSettings,
    syntax: &[SyntaxFacts],
    semantic: &[SemanticFacts],
    lint: &[LintFacts],
    ci: &[CiFacts],
) -> Option<ErrorContractFacts> {
    if !settings.enabled {
        return None;
    }

    let mut ctx = CollectCtx {
        snapshot,
        settings,
        syntax,
        semantic,
        max_functions: usize::try_from(settings.max_functions).unwrap_or(usize::MAX),
        max_callers: usize::try_from(settings.max_callers_per_function).unwrap_or(usize::MAX),
        cases: Vec::new(),
        truncated_functions: 0,
        limitations: Vec::new(),
        triggered_files: Vec::new(),
    };
    for file in &snapshot.manifest.files {
        collect_file(&mut ctx, file);
    }
    if ctx.cases.is_empty() {
        return None;
    }

    if ctx.truncated_functions > 0 {
        ctx.limitations.push(format!(
            "{} additional error-handling function(s) omitted by error_contracts.max_functions ({})",
            ctx.truncated_functions, settings.max_functions
        ));
    }

    let lint_status = summarize_lint(lint, &ctx.triggered_files);
    let ci_status = summarize_ci(ci);

    Some(ErrorContractFacts {
        schema_version: SchemaVersion,
        source_snapshot_id: snapshot.snapshot.id.clone(),
        lint_status,
        ci_status,
        cases: ctx.cases,
        truncated_functions: ctx.truncated_functions,
        limitations: ctx.limitations,
    })
}

fn collect_file<'a>(ctx: &mut CollectCtx<'a>, file: &'a FileChange) {
    let Some((old, new, language)) = eligible_modified_file(file) else {
        return;
    };
    let (Ok((_, base_text)), Ok((_, head_text))) = (
        ctx.snapshot.blob(SourceSide::DiffBase, &old.path),
        ctx.snapshot.blob(SourceSide::Head, &new.path),
    ) else {
        return;
    };
    let base_fns = match functions(language, old.path.as_str(), &base_text) {
        Ok(fns) => fns,
        Err(err) => {
            ctx.limitations
                .push(format!("{}: BASE AST parse failed ({err})", old.path));
            return;
        }
    };
    let head_fns = match functions(language, new.path.as_str(), &head_text) {
        Ok(fns) => fns,
        Err(err) => {
            ctx.limitations
                .push(format!("{}: HEAD AST parse failed ({err})", new.path));
            return;
        }
    };

    let head_changed = file.changed_lines(SourceSide::Head);
    let head_syntax: Vec<&SyntaxFact> = ctx
        .syntax
        .iter()
        .filter(|d| d.side == SourceSide::Head && d.language == language)
        .flat_map(|d| &d.facts)
        .filter(|f| f.code_ref.path == new.path)
        .collect();
    let test_modules: Vec<(u32, u32)> = head_syntax
        .iter()
        .filter(|f| f.kind == SyntaxKind::TestModule)
        .map(|f| (f.code_ref.start_line, f.code_ref.end_line))
        .collect();

    for head_fn in &head_fns {
        if head_fn.is_test_or_drop
            || test_modules
                .iter()
                .any(|&(s, e)| s <= head_fn.fn_start && head_fn.fn_end <= e)
            || !intersects(&head_changed, head_fn.fn_start, head_fn.fn_end)
        {
            continue;
        }

        let base_fn = match_base_function(&base_fns, head_fn, file);
        let removed_propagation = base_fn
            .map(|b| propagation_removed(language, b, head_fn))
            .unwrap_or_default();
        let mut triggers = collect_triggers(
            &head_syntax,
            head_fn,
            &head_changed,
            ctx.snapshot,
            &new.path,
            &removed_propagation,
        );
        if triggers.is_empty() {
            continue;
        }

        if ctx.cases.len() >= ctx.max_functions {
            ctx.truncated_functions = ctx.truncated_functions.saturating_add(1);
            continue;
        }

        triggers.sort_by_key(|t| (t.code_ref.start_line, t.kind));
        if !ctx.triggered_files.iter().any(|(_, p)| p == &new.path) {
            ctx.triggered_files.push((file, new.path.clone()));
        }

        let case = build_case(
            ctx,
            CaseInput {
                language,
                old_path: &old.path,
                new_path: &new.path,
                base_fn,
                head_fn,
                triggers,
                removed_propagation,
            },
        );
        ctx.cases.push(case);
    }
}

fn eligible_modified_file(file: &FileChange) -> Option<(&FileSide, &FileSide, Language)> {
    if file.hidden() {
        return None;
    }

    // Only existing files have a base-revision contract to compare against.
    let (Some(old), Some(new)) = (&file.old, &file.new) else {
        return None;
    };
    if classify(new.path.as_str(), false) == PathClass::Test
        || classify(old.path.as_str(), false) == PathClass::Test
    {
        return None;
    }

    let (language, _) = source_language(new.path.as_str())?;
    matches!(
        language,
        Language::Rust | Language::Typescript | Language::Python
    )
    .then_some((old, new, language))
}

struct CaseInput<'a> {
    language: Language,
    old_path: &'a RepoPath,
    new_path: &'a RepoPath,
    base_fn: Option<&'a FunctionInfo>,
    head_fn: &'a FunctionInfo,
    triggers: Vec<ErrorTrigger>,
    removed_propagation: Vec<String>,
}

fn build_case(ctx: &CollectCtx<'_>, input: CaseInput<'_>) -> ErrorContractCase {
    let mut case_limits = Vec::new();
    let base_function = input.base_fn.and_then(|b| {
        fn_ref(
            ctx,
            SourceSide::DiffBase,
            input.old_path,
            b,
            "BASE",
            &mut case_limits,
        )
    });
    let head_function = fn_ref(
        ctx,
        SourceSide::Head,
        input.new_path,
        input.head_fn,
        "HEAD",
        &mut case_limits,
    );
    let base_docs = input.base_fn.and_then(|b| {
        doc_ref(
            ctx,
            SourceSide::DiffBase,
            input.old_path,
            b,
            "BASE",
            &mut case_limits,
        )
    });
    let head_docs = doc_ref(
        ctx,
        SourceSide::Head,
        input.new_path,
        input.head_fn,
        "HEAD",
        &mut case_limits,
    );
    let docs_changed = match (&base_docs, &head_docs) {
        (Some(b), Some(h)) => b.code_ref.content_sha256 != h.code_ref.content_sha256,
        (None, None) => false,
        _ => true,
    };
    if base_docs.is_none() {
        case_limits.push(format!(
            "no BASE doc comment or docstring found on `{}`",
            input.head_fn.symbol
        ));
    }

    let resolved = resolve(
        ctx.snapshot,
        &CallerQuery {
            path: input.new_path,
            base_path: (input.old_path != input.new_path).then_some(input.old_path),
            leaf: &input.head_fn.leaf,
            base_leaf: input.base_fn.map(|b| b.leaf.as_str()),
            head_fn: (input.head_fn.fn_start, input.head_fn.fn_end),
            max_callers: ctx.max_callers,
            max_function_lines: ctx.settings.max_function_lines,
        },
        ctx.semantic,
        ctx.syntax,
    );
    case_limits.extend(resolved.limitations);
    if resolved.caller_tests.is_empty() {
        case_limits.push(format!(
            "no test referencing `{}` was found in the snapshot",
            input.head_fn.symbol
        ));
    }

    let first_detail = input
        .triggers
        .first()
        .map_or("error handler", |t| t.detail.as_str());
    let suggested_error_test = default_error_path_test(
        input.language,
        input.new_path,
        &input.head_fn.symbol,
        first_detail,
    );

    ErrorContractCase {
        path: input.new_path.clone(),
        base_path: (input.old_path != input.new_path).then(|| input.old_path.clone()),
        language: input.language,
        symbol: input.head_fn.symbol.clone(),
        triggers: input.triggers,
        base_propagation_removed: input.removed_propagation,
        base_function,
        head_function,
        base_docs,
        head_docs,
        docs_changed,
        caller_source: resolved.source,
        callers: resolved.callers,
        caller_tests: resolved.caller_tests,
        limitations: case_limits,
        suggested_error_test,
    }
}

fn fn_ref(
    ctx: &CollectCtx<'_>,
    side: SourceSide,
    path: &RepoPath,
    func: &FunctionInfo,
    side_label: &str,
    limitations: &mut Vec<String>,
) -> Option<CodeRef> {
    let label = format!("{side_label} enclosing function `{}`", func.symbol);
    bounded_ref(
        ctx.snapshot,
        SpanWindow {
            side,
            path,
            start: func.fn_start,
            end: func.fn_end,
            max_lines: ctx.settings.max_function_lines,
            label: &label,
        },
        limitations,
    )
}

fn doc_ref(
    ctx: &CollectCtx<'_>,
    side: SourceSide,
    path: &RepoPath,
    func: &FunctionInfo,
    side_label: &str,
    limitations: &mut Vec<String>,
) -> Option<DocContract> {
    let (start, end) = func.doc_span?;
    let label = format!("{side_label} docs of `{}`", func.symbol);
    bounded_ref(
        ctx.snapshot,
        SpanWindow {
            side,
            path,
            start,
            end,
            max_lines: ctx.settings.max_doc_lines,
            label: &label,
        },
        limitations,
    )
    .map(|code_ref| DocContract {
        code_ref,
        mentions_errors: func.doc_mentions_errors,
    })
}

fn intersects(ranges: &[(u32, u32)], start: u32, end: u32) -> bool {
    ranges.iter().any(|&(s, e)| s <= end && start <= e)
}

fn match_base_function<'a>(
    base_fns: &'a [FunctionInfo],
    head_fn: &FunctionInfo,
    file: &FileChange,
) -> Option<&'a FunctionInfo> {
    if let Some(exact) = base_fns.iter().find(|b| b.symbol == head_fn.symbol) {
        return Some(exact);
    }

    if let Some(by_leaf) = base_fns.iter().find(|b| b.leaf == head_fn.leaf) {
        return Some(by_leaf);
    }

    // Renamed function: match the BASE function overlapping the hunk that overlaps `head_fn`.
    let base_ranges: Vec<(u32, u32)> = file
        .hunks
        .iter()
        .filter(|h| {
            let new_end = h
                .new_start
                .saturating_add(h.new_lines.max(1))
                .saturating_sub(1);
            h.new_start <= head_fn.fn_end && head_fn.fn_start <= new_end && h.old_lines > 0
        })
        .map(|h| {
            (
                h.old_start,
                h.old_start.saturating_add(h.old_lines).saturating_sub(1),
            )
        })
        .collect();
    base_fns
        .iter()
        .find(|b| intersects(&base_ranges, b.fn_start, b.fn_end))
}

fn propagation_removed(
    language: Language,
    base: &FunctionInfo,
    head: &FunctionInfo,
) -> Vec<String> {
    let mut notes = Vec::new();
    match language {
        Language::Rust => {
            if base.returns_result && !head.returns_result {
                notes.push("signature no longer returns Result".into());
            }

            if base.try_ops > head.try_ops {
                notes.push(format!(
                    "`?` propagation count dropped ({} -> {})",
                    base.try_ops, head.try_ops
                ));
            }

            if base.err_exprs > head.err_exprs {
                notes.push(format!(
                    "explicit `Err`/`bail!` count dropped ({} -> {})",
                    base.err_exprs, head.err_exprs
                ));
            }
        }
        Language::Typescript | Language::Python => {
            if base.raises_or_throws > head.raises_or_throws {
                let verb = if language == Language::Python {
                    "raise"
                } else {
                    "throw / Promise.reject"
                };
                notes.push(format!(
                    "`{verb}` count dropped ({} -> {})",
                    base.raises_or_throws, head.raises_or_throws
                ));
            }
        }
        Language::Go => {}
    }
    notes
}

fn collect_triggers(
    head_syntax: &[&SyntaxFact],
    head_fn: &FunctionInfo,
    head_changed: &[(u32, u32)],
    snapshot: &LocalSnapshot,
    path: &RepoPath,
    removed_propagation: &[String],
) -> Vec<ErrorTrigger> {
    let mut triggers: Vec<ErrorTrigger> = head_syntax
        .iter()
        .filter(|f| {
            f.in_change
                && TRIGGER_KINDS.contains(&f.kind)
                && f.code_ref.start_line >= head_fn.fn_start
                && f.code_ref.end_line <= head_fn.fn_end
        })
        .map(|f| ErrorTrigger {
            kind: f.kind,
            code_ref: f.code_ref.clone(),
            detail: f.detail.clone(),
        })
        .collect();

    // Catch Rust signature changes where `Result<T, E> -> T` removed `?` and introduced a
    // fallback combinator (`.unwrap_or*` / `.map_or*` / `.or_else`) whose HEAD fn no longer
    // returns `Result`.
    if !removed_propagation.is_empty() {
        for &(start, end, ref detail) in &head_fn.fallback_combinators {
            if !intersects(head_changed, start, end) {
                continue;
            }

            let already = triggers.iter().any(|t| {
                t.kind == SyntaxKind::ErrorFallback
                    && t.code_ref.start_line <= end
                    && start <= t.code_ref.end_line
            });
            if !already && let Ok(code_ref) = snapshot.code_ref(SourceSide::Head, path, start, end)
            {
                triggers.push(ErrorTrigger {
                    kind: SyntaxKind::ErrorFallback,
                    code_ref,
                    detail: detail.clone(),
                });
            }
        }
    }

    triggers
}

#[derive(Clone, Copy)]
struct SpanWindow<'a> {
    side: SourceSide,
    path: &'a RepoPath,
    start: u32,
    end: u32,
    max_lines: u32,
    label: &'a str,
}

fn bounded_ref(
    snapshot: &LocalSnapshot,
    window: SpanWindow<'_>,
    limitations: &mut Vec<String>,
) -> Option<CodeRef> {
    let len = window.end.saturating_sub(window.start).saturating_add(1);
    if len > window.max_lines {
        limitations.push(format!(
            "{} ({}:{}-{}, {len} lines) exceeds limit ({} lines)",
            window.label, window.path, window.start, window.end, window.max_lines
        ));
        return None;
    }

    match snapshot.code_ref(window.side, window.path, window.start, window.end) {
        Ok(r) => Some(r),
        Err(err) => {
            limitations.push(format!(
                "{} ({}:{}-{}) unreadable: {err}",
                window.label, window.path, window.start, window.end
            ));
            None
        }
    }
}
