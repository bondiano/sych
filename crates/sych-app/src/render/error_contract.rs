//! Error-handling contract evidence in a Markdown review report, keeping lint status, CI status
//! and contract evidence in separate subsections.

use std::fmt::Write;

use sych_core::error_contract::{CallerSource, ErrorContractFacts};

use super::{md, tag};

pub(super) fn error_contracts(out: &mut String, facts: Option<&ErrorContractFacts>) {
    let Some(facts) = facts else {
        return;
    };

    out.push_str("\n## Error-handling contracts\n\n");

    out.push_str("### Lint status\n\n");
    if facts.lint_status.is_empty() {
        out.push_str("- none ran (separate from contract evidence)\n");
    } else {
        for lint in &facts.lint_status {
            let _ = writeln!(
                out,
                "- {} ({}): {} on changed lines ({} total) — {}",
                md(&lint.linter),
                tag(&lint.status),
                lint.changed_line_diagnostics,
                lint.total_diagnostics,
                md(&lint.summary)
            );
        }
    }

    out.push_str("\n### CI status\n\n");
    if facts.ci_status.is_empty() {
        out.push_str("- none imported (separate from contract evidence)\n");
    } else {
        for ci in &facts.ci_status {
            let binding = if ci.head_bound {
                "HEAD-bound"
            } else {
                "STALE/UNBOUND"
            };
            let _ = writeln!(
                out,
                "- {} ({}, {binding}): passed {}, failed {}, errored {}, skipped {}, diagnostics {} — {}",
                md(&ci.report),
                tag(&ci.format),
                ci.tests_passed,
                ci.tests_failed,
                ci.tests_errored,
                ci.tests_skipped,
                ci.diagnostics,
                md(&ci.summary)
            );
        }
    }

    out.push_str("\n### Contract evidence\n\n");
    for case in &facts.cases {
        let caller_mode = match case.caller_source {
            CallerSource::Lsp => "LSP",
            CallerSource::TextSearchFallback => "text search fallback (LSP unavailable)",
        };
        let docs = match (&case.base_docs, &case.head_docs, case.docs_changed) {
            (Some(_), Some(_), true) => "BASE docs present, updated on HEAD",
            (Some(_), Some(_), false) => "BASE docs present, unchanged on HEAD",
            (Some(_), None, _) => "BASE docs removed on HEAD",
            (None, Some(_), _) => "docs added on HEAD (none on BASE)",
            (None, None, _) => "no docs on BASE or HEAD",
        };
        let _ = writeln!(
            out,
            "- `{}` in {} ({}): {} trigger(s); {docs}; {} caller(s), {} test ref(s) via {caller_mode}",
            md(&case.symbol),
            md(case.path.as_str()),
            tag(&case.language),
            case.triggers.len(),
            case.callers.len(),
            case.caller_tests.len()
        );
        for removed in &case.base_propagation_removed {
            let _ = writeln!(out, "  - base propagation: {}", md(removed));
        }
        for limitation in &case.limitations {
            let _ = writeln!(out, "  - limitation: {}", md(limitation));
        }
        let _ = writeln!(
            out,
            "  - error-path test needed: {}",
            md(&case.suggested_error_test)
        );
    }
    if facts.truncated_functions > 0 {
        let _ = writeln!(
            out,
            "- truncated: {} additional triggered function(s) omitted by error_contracts.max_functions",
            facts.truncated_functions
        );
    }

    for limitation in &facts.limitations {
        let _ = writeln!(out, "- limitation: {}", md(limitation));
    }
}
