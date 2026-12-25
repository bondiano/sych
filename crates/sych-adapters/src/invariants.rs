//! Deterministic source-backed business-invariant collector across Rust, TypeScript/JS,
//! Go, and Python for `state_transition`, `cache_consistency`, and `idempotency`.
//!
//! Executes zero repository code: inspects pinned `DIFF_BASE` and `HEAD` snapshots, LSP
//! semantic facts when ready, and matched head-bound `#288` CI test results.

mod detect;
mod extract;
mod sources;
mod span;
mod tests_lookup;

use sych_core::effects::EffectLedger;
use sych_core::invariants::{InvariantCase, InvariantDomain, InvariantFacts, InvariantSettings};
use sych_core::{
    CiCheckRun, CiFacts, CodeRef, FileChange, FileSide, Language, PathClass, RepoPath,
    SchemaVersion, SemanticFacts, SourceSide, SyntaxFact, SyntaxFacts, SyntaxKind, classify,
    glob_match, is_secret_path, source_language,
};

use crate::git::LocalSnapshot;
use detect::{DetectInput, detect_domains};
use extract::{ExtractedItem, ParsedFile, parse_file};
use sources::{SourceCollectInput, collect_sources};
use span::{SpanWindow, bounded_ref};
use tests_lookup::{TestLookupInput, lookup_existing_tests};

/// Inputs for bounded business-invariant fact collection.
pub struct CollectInput<'a> {
    pub snapshot: &'a LocalSnapshot,
    pub settings: &'a InvariantSettings,
    pub syntax: &'a [SyntaxFacts],
    pub semantic: &'a [SemanticFacts],
    pub ledger: &'a EffectLedger,
    pub ci: &'a [CiFacts],
    pub ci_checks: &'a [CiCheckRun],
    pub fixture_paths: &'a [String],
}

/// Collects bounded source-backed business-invariant cases from modified production files.
/// Returns `None` when disabled or when no enabled invariant domain triggers.
#[must_use]
pub fn collect(input: &CollectInput<'_>) -> Option<InvariantFacts> {
    if !input.settings.enabled || input.settings.domains.is_empty() {
        return None;
    }

    let max_cases = usize::try_from(input.settings.max_cases).unwrap_or(usize::MAX);
    let mut cases = Vec::new();
    let mut truncated_cases = 0u32;
    let mut limitations = Vec::new();

    for file in &input.snapshot.manifest.files {
        collect_file(
            input,
            file,
            max_cases,
            &mut cases,
            &mut truncated_cases,
            &mut limitations,
        );
    }

    if cases.is_empty() {
        return None;
    }

    if truncated_cases > 0 {
        limitations.push(format!(
            "{truncated_cases} additional invariant case(s) omitted by invariants.max_cases ({})",
            input.settings.max_cases
        ));
    }

    Some(InvariantFacts {
        schema_version: SchemaVersion,
        source_snapshot_id: input.snapshot.snapshot.id.clone(),
        verify_mode: input.settings.verify_mode,
        max_attempts: input.settings.effective_max_attempts(),
        max_cost_micro_usd: Some(input.settings.effective_max_cost_micro_usd()),
        timeout_seconds: input.settings.effective_timeout_seconds(),
        cases,
        truncated_cases,
        limitations,
    })
}

fn collect_file(
    input: &CollectInput<'_>,
    file: &FileChange,
    max_cases: usize,
    cases: &mut Vec<InvariantCase>,
    truncated_cases: &mut u32,
    limitations: &mut Vec<String>,
) {
    let Some((old, new, language)) = eligible_file(file, input.fixture_paths) else {
        return;
    };
    let Ok((_, head_text)) = input.snapshot.blob(SourceSide::Head, &new.path) else {
        return;
    };
    let base_text = old
        .and_then(|o| input.snapshot.blob(SourceSide::DiffBase, &o.path).ok())
        .map(|(_, text)| text);

    let head_parsed = match parse_file(language, new.path.as_str(), &head_text) {
        Ok(parsed) => parsed,
        Err(err) => {
            limitations.push(format!("{}: HEAD parse failed ({err})", new.path));
            return;
        }
    };
    let base_parsed = match (old, base_text.as_deref()) {
        (Some(o), Some(text)) => match parse_file(language, o.path.as_str(), text) {
            Ok(parsed) => Some(parsed),
            Err(err) => {
                limitations.push(format!("{}: BASE parse failed ({err})", o.path));
                None
            }
        },
        _ => None,
    };

    let head_changed = file.changed_lines(SourceSide::Head);
    let head_syntax: Vec<&SyntaxFact> = input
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

    for head_fn in &head_parsed.functions {
        if head_fn.is_test
            || test_modules
                .iter()
                .any(|&(s, e)| s <= head_fn.fn_start && head_fn.fn_end <= e)
            || !intersects(&head_changed, head_fn.fn_start, head_fn.fn_end)
        {
            continue;
        }

        let base_fn = base_parsed
            .as_ref()
            .and_then(|bp| match_base_fn(&bp.functions, head_fn, file));
        let triggered = detect_domains(&DetectInput {
            settings: input.settings,
            path: &new.path,
            base_text: base_text.as_deref(),
            head_text: &head_text,
            base_fn,
            head_fn,
            head_syntax: &head_syntax,
            head_types: &head_parsed.types,
            ledger: input.ledger,
        });
        for (domain, trigger_detail) in triggered {
            if cases.len() >= max_cases {
                *truncated_cases = truncated_cases.saturating_add(1);
                continue;
            }

            let case = build_case(
                input,
                BuildCaseInput {
                    domain,
                    trigger_detail,
                    language,
                    old_path: old.map(|o| &o.path),
                    new_path: &new.path,
                    base_text: base_text.as_deref(),
                    head_text: &head_text,
                    base_parsed: base_parsed.as_ref(),
                    head_parsed: &head_parsed,
                    base_fn,
                    head_fn,
                    head_changed: &head_changed,
                },
            );
            cases.push(case);
        }
    }
}

struct BuildCaseInput<'a> {
    domain: InvariantDomain,
    trigger_detail: String,
    language: Language,
    old_path: Option<&'a RepoPath>,
    new_path: &'a RepoPath,
    base_text: Option<&'a str>,
    head_text: &'a str,
    base_parsed: Option<&'a ParsedFile>,
    head_parsed: &'a ParsedFile,
    base_fn: Option<&'a ExtractedItem>,
    head_fn: &'a ExtractedItem,
    head_changed: &'a [(u32, u32)],
}

fn build_case(input: &CollectInput<'_>, case_in: BuildCaseInput<'_>) -> InvariantCase {
    let mut case_limits = Vec::new();
    let max_lines = input.settings.max_span_lines;

    let affected_change = changed_refs(
        input.snapshot,
        case_in.new_path,
        case_in.head_fn,
        case_in.head_changed,
        max_lines,
    );
    let base_function = case_in.old_path.zip(case_in.base_fn).and_then(|(p, b)| {
        let label = format!("BASE function `{}`", b.symbol);
        bounded_ref(
            input.snapshot,
            SpanWindow {
                side: SourceSide::DiffBase,
                path: p,
                start: b.fn_start,
                end: b.fn_end,
                max_lines,
                label: &label,
            },
            &mut case_limits,
        )
    });
    let head_label = format!("HEAD function `{}`", case_in.head_fn.symbol);
    let head_function = bounded_ref(
        input.snapshot,
        SpanWindow {
            side: SourceSide::Head,
            path: case_in.new_path,
            start: case_in.head_fn.fn_start,
            end: case_in.head_fn.fn_end,
            max_lines,
            label: &head_label,
        },
        &mut case_limits,
    );

    let sources = collect_sources(
        &SourceCollectInput {
            snapshot: input.snapshot,
            settings: input.settings,
            semantic: input.semantic,
            domain: case_in.domain,
            language: case_in.language,
            old_path: case_in.old_path,
            new_path: case_in.new_path,
            base_text: case_in.base_text,
            head_text: case_in.head_text,
            base_parsed: case_in.base_parsed,
            head_parsed: case_in.head_parsed,
            base_fn: case_in.base_fn,
            head_fn: case_in.head_fn,
            base_function: base_function.as_ref(),
        },
        &mut case_limits,
    );

    let (existing_tests, test_limits) = lookup_existing_tests(&TestLookupInput {
        snapshot: input.snapshot,
        path: case_in.new_path,
        leaf: &case_in.head_fn.leaf,
        symbol: &case_in.head_fn.symbol,
        head_fn: (case_in.head_fn.fn_start, case_in.head_fn.fn_end),
        semantic: input.semantic,
        syntax: input.syntax,
        ci: input.ci,
        ci_checks: input.ci_checks,
        max_tests: usize::try_from(input.settings.max_tests_per_case).unwrap_or(usize::MAX),
    });
    case_limits.extend(test_limits);

    InvariantCase {
        domain: case_in.domain,
        path: case_in.new_path.clone(),
        base_path: case_in.old_path.filter(|p| *p != case_in.new_path).cloned(),
        language: case_in.language,
        symbol: case_in.head_fn.symbol.clone(),
        trigger_detail: case_in.trigger_detail,
        affected_change,
        base_function,
        head_function,
        sources,
        existing_tests,
        limitations: case_limits,
    }
}

fn eligible_file<'a>(
    file: &'a FileChange,
    fixture_paths: &[String],
) -> Option<(Option<&'a FileSide>, &'a FileSide, Language)> {
    if file.hidden() {
        return None;
    }

    let new = file.new.as_ref()?;
    if is_secret_path(new.path.as_str())
        || classify(new.path.as_str(), false) == PathClass::Test
        || fixture_paths
            .iter()
            .any(|g| glob_match(g, new.path.as_str()))
    {
        return None;
    }

    if let Some(old) = &file.old
        && classify(old.path.as_str(), false) == PathClass::Test
    {
        return None;
    }

    let (language, _) = source_language(new.path.as_str())?;
    Some((file.old.as_ref(), new, language))
}

fn intersects(ranges: &[(u32, u32)], start: u32, end: u32) -> bool {
    ranges.iter().any(|&(s, e)| s <= end && start <= e)
}

fn match_base_fn<'a>(
    base_fns: &'a [ExtractedItem],
    head_fn: &ExtractedItem,
    file: &FileChange,
) -> Option<&'a ExtractedItem> {
    if let Some(exact) = base_fns.iter().find(|b| b.symbol == head_fn.symbol) {
        return Some(exact);
    }

    if let Some(by_leaf) = base_fns.iter().find(|b| b.leaf == head_fn.leaf) {
        return Some(by_leaf);
    }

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

fn changed_refs(
    snapshot: &LocalSnapshot,
    path: &RepoPath,
    head_fn: &ExtractedItem,
    head_changed: &[(u32, u32)],
    max_lines: u32,
) -> Vec<CodeRef> {
    let mut out = Vec::new();
    for &(s, e) in head_changed {
        let cs = s.max(head_fn.fn_start);
        let ce = e.min(head_fn.fn_end);
        if cs > ce {
            continue;
        }

        let ce = ce.min(cs.saturating_add(max_lines.saturating_sub(1)));
        if let Ok(r) = snapshot.code_ref(SourceSide::Head, path, cs, ce) {
            out.push(r);
        }
    }
    if out.is_empty()
        && let Ok(r) = snapshot.code_ref(
            SourceSide::Head,
            path,
            head_fn.fn_start,
            head_fn
                .fn_end
                .min(head_fn.fn_start.saturating_add(max_lines.saturating_sub(1))),
        )
    {
        out.push(r);
    }

    out
}
