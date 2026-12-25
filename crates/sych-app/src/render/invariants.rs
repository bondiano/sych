//! Business-invariant section in Markdown reports: displays verification mode and bounds,
//! collected source-backed cases, and strictly separates confirmed regressions from unverified
//! hypotheses.

use std::fmt::Write as _;

use sych_core::invariants::{
    InvariantFacts, InvariantLink, InvariantSettings, InvariantVerificationKind,
    InvariantVerifyMode,
};
use sych_core::{
    CodeRef, ReportCodeLinks, ReportFinding, ReportUnresolved, ReportView, safe_http_url,
};

use super::{Report, code_ref, md, tag};

pub(super) fn business_invariants(out: &mut String, report: &Report, view: &ReportView) {
    let confirmed: Vec<_> = view
        .findings
        .iter()
        .filter(|f| f.invariant.is_some())
        .collect();
    let hypotheses: Vec<_> = view
        .gaps
        .unresolved_candidates
        .iter()
        .filter(|c| c.invariant.is_some())
        .collect();
    let facts = report.invariant_facts.as_deref();

    if facts.is_none() && confirmed.is_empty() && hypotheses.is_empty() {
        return;
    }

    let links = view.header.code_links.as_ref();
    let defaults = InvariantSettings::default();
    let (verify_mode, max_attempts, max_cost, timeout_seconds) = match facts {
        Some(f) => (
            f.verify_mode,
            if f.max_attempts > 0 {
                f.max_attempts
            } else {
                defaults.effective_max_attempts()
            },
            f.max_cost_micro_usd,
            if f.timeout_seconds > 0 {
                f.timeout_seconds
            } else {
                defaults.effective_timeout_seconds()
            },
        ),
        None => (
            defaults.verify_mode,
            defaults.effective_max_attempts(),
            Some(defaults.effective_max_cost_micro_usd()),
            defaults.effective_timeout_seconds(),
        ),
    };
    out.push_str("\n## Business invariants\n\n");
    let boundary = match verify_mode {
        InvariantVerifyMode::StaticOnly => "static\\_only (no-execution boundary preserved)",
        InvariantVerifyMode::ExistingTests => "existing\\_tests",
        InvariantVerifyMode::FocusedTest => "focused\\_test (opt-in isolated execution)",
    };
    let cost_cap = max_cost.map_or_else(|| "unbounded".into(), |c| format!("{c} micro-USD"));
    let _ = writeln!(
        out,
        "- verification mode: **{boundary}**; limits: max\\_attempts {max_attempts}, \
         max\\_cost {cost_cap}, timeout {timeout_seconds}s"
    );

    if let Some(facts) = facts {
        write_collected_cases(out, facts);
    }

    write_confirmed_and_hypotheses(out, &confirmed, &hypotheses, links);
}

fn write_collected_cases(out: &mut String, facts: &InvariantFacts) {
    out.push_str("\n### Collected invariant cases\n\n");
    for case in &facts.cases {
        let _ = writeln!(
            out,
            "- [{}] `{}` in {} ({}): {} — {} source(s), {} existing test(s)",
            md(case.domain.as_str()),
            md(&case.symbol),
            md(case.path.as_str()),
            tag(&case.language),
            md(&case.trigger_detail),
            case.sources.len(),
            case.existing_tests.len(),
        );
        for test in &case.existing_tests {
            let ci = test
                .ci_status
                .map_or_else(|| "unmatched CI".into(), |s| format!("CI {}", tag(&s)));
            let url = test
                .ci_job_url
                .as_deref()
                .and_then(safe_http_url)
                .map_or_else(String::new, |u| format!(" ([job]({u}))"));
            let _ = writeln!(
                out,
                "  - existing test `{}` at {}:{} ({ci}{url})",
                md(&test.name),
                md(test.code_ref.path.as_str()),
                test.code_ref.start_line
            );
        }
        for limitation in &case.limitations {
            let _ = writeln!(out, "  - limitation: {}", md(limitation));
        }
    }
    if facts.truncated_cases > 0 {
        let _ = writeln!(
            out,
            "- truncated: {} additional case(s) omitted by invariants.max\\_cases",
            facts.truncated_cases
        );
    }

    for limitation in &facts.limitations {
        let _ = writeln!(out, "- limitation: {}", md(limitation));
    }
}

fn write_confirmed_and_hypotheses(
    out: &mut String,
    confirmed: &[&ReportFinding],
    hypotheses: &[&ReportUnresolved],
    links: Option<&ReportCodeLinks>,
) {
    out.push_str("\n### Confirmed regressions\n\n");
    if confirmed.is_empty() {
        out.push_str("- none\n");
    } else {
        for finding in confirmed {
            let Some(link) = &finding.invariant else {
                continue;
            };
            let badge = match link.verification_kind {
                InvariantVerificationKind::ExecutedRegression => "EXECUTED\\_REGRESSION",
                InvariantVerificationKind::StaticRegression => "STATIC\\_REGRESSION",
                InvariantVerificationKind::Hypothesis => "HYPOTHESIS",
            };
            let _ = writeln!(
                out,
                "- **{badge}** [{}] {}: {}",
                md(link.domain.as_str()),
                tag(&finding.severity),
                md(&finding.title)
            );
            write_link_details(out, link, links);
        }
    }

    out.push_str("\n### Unverified hypotheses\n\n");
    if hypotheses.is_empty() {
        out.push_str("- none\n");
    } else {
        for candidate in hypotheses {
            let Some(link) = &candidate.invariant else {
                continue;
            };
            let _ = writeln!(
                out,
                "- **HYPOTHESIS** ({}) [{}]: {}",
                tag(&candidate.verification_status),
                md(link.domain.as_str()),
                md(&link.invariant_statement)
            );
            write_link_details(out, link, links);
            for limitation in &candidate.limitations {
                let _ = writeln!(out, "  - limitation: {}", md(limitation));
            }
        }
    }
}

fn write_link_details(out: &mut String, link: &InvariantLink, links: Option<&ReportCodeLinks>) {
    let _ = writeln!(out, "  - invariant: {}", md(&link.invariant_statement));
    let _ = writeln!(out, "  - mismatch: {}", md(&link.observable_mismatch));
    write_refs(out, "invariant source", &link.invariant_sources, links);
    write_refs(out, "affected change", &link.affected_changes, links);
    if !link.existing_tests.is_empty() {
        let joined: Vec<String> = link.existing_tests.iter().map(|t| md(t)).collect();
        let _ = writeln!(out, "  - existing tests: {}", joined.join(", "));
    }

    if let Some(spec) = &link.focused_test {
        let _ = writeln!(
            out,
            "  - focused test `{}`: {} -> expected [{}]",
            md(&spec.name),
            md(&spec.action),
            spec.expected_events
                .iter()
                .map(|e| md(e))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
}

fn write_refs(out: &mut String, label: &str, refs: &[CodeRef], links: Option<&ReportCodeLinks>) {
    for r in refs {
        let _ = writeln!(out, "  - {label}: {}", code_ref(r, links));
    }
}
