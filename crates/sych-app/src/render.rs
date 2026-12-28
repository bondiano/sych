//! JSON and Markdown renderers of a saved review. Repository text is data: it is
//! escaped for Markdown/HTML, and terminal control characters never reach the output raw.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use sych_core::architecture::ArchitectureFacts;
use sych_core::broker::EvidencePacket;
use sych_core::config::{PolicyDiff, Provenance};
use sych_core::db_schema::DbSchemaFacts;
use sych_core::deploy_context::DeployContextFacts;
use sych_core::effects::EffectLedger;
use sych_core::error_contract::ErrorContractFacts;
use sych_core::invariants::InvariantFacts;
use sych_core::runtime_decision::RuntimeDecision;
use sych_core::runtime_obs::ObservationComparison;
use sych_core::{
    CiCheckRun, CiFacts, CodeRef, DiffManifest, Evidence, EvidenceManifest, ExternalInputManifest,
    HistoryFinding, LintFacts, Obligation, ObligationStatus, PolicySnapshot, PolicySource,
    ProjectHistory, PullRequestStatus, ReportCodeLinks, ReportFinding, ReportView, ReviewResult,
    ReviewTarget, SchemaVersion, SemanticFacts, Severity, SnapshotHeadKind, SourceSnapshot,
    SyntaxFacts, UsageSummary, code_link, safe_http_url,
};

use crate::report_view::markdown as report_markdown;

/// Policy diagnostics of a run: effective-config provenance and the head's proposed diff.
#[derive(Serialize, Deserialize)]
pub struct PolicyReview {
    pub schema_version: SchemaVersion,
    pub provenance: Vec<Provenance>,
    pub diff: PolicyDiff,
}

/// Everything a saved run consists of; `review` and `show` render the same document.
#[derive(Serialize, Deserialize)]
pub struct Report {
    /// `null` once source data outlived its shorter retention; the result stays readable.
    pub snapshot: Option<SourceSnapshot>,
    pub diff_manifest: Option<DiffManifest>,
    pub policy: PolicySnapshot,
    pub policy_review: PolicyReview,
    pub external_input_manifest: ExternalInputManifest,
    pub evidence_manifest: EvidenceManifest,
    pub evidence: Vec<Evidence>,
    pub semantic_facts: Vec<SemanticFacts>,
    pub syntax_facts: Vec<SyntaxFacts>,
    pub ci_facts: Vec<CiFacts>,
    /// Normalized GitHub check runs and GitLab job results bound to exact revisions and configs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ci_checks: Vec<CiCheckRun>,
    /// Effects of the changed code, matched base to head, and the bound registry.
    #[serde(default)]
    pub effect_ledger: EffectLedger,
    /// Diagnostics of the pinned linters on the head's changed files.
    #[serde(default)]
    pub lint_facts: Vec<LintFacts>,
    /// The architecture checks of each project the change touches, on both sides.
    #[serde(default)]
    pub architecture_facts: Vec<ArchitectureFacts>,
    /// Database and application schema checks when `schema_lint` is enabled.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub db_schema_facts: Vec<DbSchemaFacts>,
    /// Bounded error-handling contract facts (separate lint status, CI status and contract evidence).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_contract_facts: Option<ErrorContractFacts>,
    /// Bounded deployment, permission and observability context facts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deploy_context_facts: Option<DeployContextFacts>,
    /// Bounded source-backed business-invariant facts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invariant_facts: Option<Box<InvariantFacts>>,
    /// Structured `DIFF_BASE` vs `HEAD` runtime observation comparisons.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runtime_comparisons: Vec<ObservationComparison>,
    /// Multi-round runtime stability decisions (`#368`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runtime_decisions: Vec<RuntimeDecision>,
    pub context_packets: Vec<EvidencePacket>,
    pub review_result: ReviewResult,
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Format {
    Json,
    Markdown,
}

/// Output formats of `sych review` and `sych show`.
#[derive(Clone, Copy, clap::ValueEnum)]
pub enum ReportFormat {
    Json,
    Markdown,
    /// Self-contained offline HTML report
    Html,
    /// Structured findings with excerpts, change hunks and fix previews
    ReportView,
    /// SARIF 2.1.0 for code scanning
    Sarif,
}

mod architecture;
mod ci;
mod db_schema;
mod deploy_context;
mod error_contract;
mod invariants;
mod project;
mod requirements;
mod runtime_obs;

use architecture::{architecture, explanation};
use ci::ci_evidence;
use db_schema::db_schema;
use deploy_context::deploy_context;
use error_contract::error_contracts;
use invariants::business_invariants;
use project::{write_markdown_project, write_summary_project};
use requirements::{write_markdown_requirements, write_summary_requirements};
use runtime_obs::{kept_checks_markdown, runtime_observations};

/// Bidi overrides and isolates can make reviewed text read differently than it runs.
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// One line of untrusted text, safe to print to a terminal.
fn terminal_line(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() || is_bidi_control(c) || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn write_summary_routing(out: &mut String, routing: &sych_core::ReviewRouting) {
    match routing.requested_mode {
        Some(req) if req != routing.selected_mode => {
            let _ = writeln!(
                out,
                "Mode: {} (requested {req}) — {}",
                routing.selected_mode,
                terminal_line(&routing.reason)
            );
        }
        _ => {
            let _ = writeln!(
                out,
                "Mode: {} — {}",
                routing.selected_mode,
                terminal_line(&routing.reason)
            );
        }
    }
    if !routing.skipped_checks.is_empty() {
        let skipped: Vec<String> = routing
            .skipped_checks
            .iter()
            .map(|s| format!("{} ({})", terminal_line(&s.check), terminal_line(&s.reason)))
            .collect();
        let _ = writeln!(out, "Skipped checks: {}", skipped.join("; "));
    }
}

pub fn summary(result: &ReviewResult, head_kind: SnapshotHeadKind) -> String {
    let mut out = String::new();
    if let Some(target) = &result.target {
        let _ = write!(out, "Target: {}", terminal_line(&target.url));
        let noun = target.request_noun();
        match target.pull_request_status {
            Some(PullRequestStatus::Closed) => {
                let _ = write!(out, " (closed {noun})");
            }
            Some(PullRequestStatus::Merged) => {
                let _ = write!(out, " (merged {noun})");
            }
            _ => {}
        }
        out.push('\n');
    }

    if let Some(label) = uncommitted_label(head_kind) {
        let _ = writeln!(out, "Head: {label}");
    }

    if let Some(routing) = &result.routing {
        write_summary_routing(&mut out, routing);
    }

    let _ = write!(
        out,
        "Recommendation: {}\nCoverage: {}\nFindings:",
        tag(&result.recommendation),
        tag(&result.coverage),
    );
    let mut counts = BTreeMap::new();
    let mut findings: Vec<_> = result.findings.iter().collect();
    for finding in &findings {
        *counts.entry(finding.severity).or_insert(0) += 1;
    }
    for severity in [
        Severity::Critical,
        Severity::High,
        Severity::Medium,
        Severity::Low,
        Severity::Info,
    ] {
        let _ = write!(
            out,
            " {} {}",
            counts.get(&severity).copied().unwrap_or(0),
            tag(&severity)
        );
    }
    out.push('\n');
    findings.sort_by_key(|f| Reverse(f.severity));
    for finding in findings.into_iter().take(5) {
        let _ = write!(out, "- [{}] ", tag(&finding.severity));
        if let Some(status) = result
            .project_history
            .as_ref()
            .and_then(|h| h.status_of(finding))
        {
            let _ = write!(out, "[{}] ", tag(&status));
        }

        if let Some(anchor) = finding.anchors.first() {
            let _ = write!(
                out,
                "{}:{} ",
                terminal_line(anchor.path.as_str()),
                anchor.start_line
            );
        }

        let _ = writeln!(out, "{}", terminal_line(&finding.title));
    }
    if let Some(history) = &result.project_history {
        write_summary_history(&mut out, history);
    }

    if let Some(project_meta) = &result.project_review {
        write_summary_project(&mut out, project_meta, &result.findings);
    }

    if let Some(req) = &result.requirements_check {
        write_summary_requirements(&mut out, req);
    }

    let u = &result.usage_summary;
    if u.reused_calls > 0 {
        let _ = writeln!(
            out,
            "Reused: {} model answers of an earlier run, ${}.{:06} not spent again (--fresh asks again)",
            u.reused_calls,
            u.saved.0 / 1_000_000,
            u.saved.0 % 1_000_000
        );
    }

    let _ = writeln!(out, "Run: {}", result.run_id);
    out
}

fn write_summary_history_item(out: &mut String, entry: &HistoryFinding) {
    let _ = write!(out, "- [{}] ", tag(&entry.severity));
    if let Some(path) = &entry.path {
        let _ = write!(out, "{}", terminal_line(path.as_str()));
        if let Some(line) = entry.line {
            let _ = write!(out, ":{line}");
        }

        out.push(' ');
    }

    let _ = write!(out, "{}", terminal_line(&entry.title));
    if let Some(reason) = &entry.reason {
        let _ = write!(out, " ({})", terminal_line(reason));
    }

    out.push('\n');
}

fn write_summary_history(out: &mut String, history: &ProjectHistory) {
    let Some(compared) = history.compared_run_id else {
        out.push_str("History: first project review (no earlier run to compare)\n");
        return;
    };
    let c = &history.counts;
    let _ = write!(
        out,
        "History (vs {compared}): {} NEW, {} REMAINING, {} FIXED",
        c.new, c.remaining, c.fixed
    );
    if c.not_comparable > 0 {
        let _ = write!(out, ", {} NOT_COMPARABLE", c.not_comparable);
    }

    out.push('\n');
    if !history.fixed.is_empty() {
        out.push_str("Fixed since compared run:\n");
        for item in history.fixed.iter().take(5) {
            write_summary_history_item(out, item);
        }
    }

    if !history.not_comparable.is_empty() {
        out.push_str("Not comparable:\n");
        for item in history.not_comparable.iter().take(5) {
            write_summary_history_item(out, item);
        }
    }
}

/// Pretty JSON with DEL, C1 controls and bidi controls `\u`-escaped; serde already escapes C0.
pub fn json<T: Serialize>(value: &T) -> Result<String, serde_json::Error> {
    let text = serde_json::to_string_pretty(value)?;
    let mut out = String::with_capacity(text.len() + 1);
    for c in text.chars() {
        if c.is_control() || is_bidi_control(c) {
            // Outside strings serde emits only ASCII whitespace, which is not escaped here.
            if c.is_ascii_whitespace() {
                out.push(c);
            } else {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
        } else {
            out.push(c);
        }
    }
    out.push('\n');
    Ok(out)
}

/// Inline Markdown text: one line, no raw HTML, no active Markdown syntax, no control codes.
/// Block markers (`#`, `-`, `+`, `1.`) only act at the start, where list items place the text.
pub(crate) fn md(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut leading_digits = true;
    for (i, c) in text.chars().enumerate() {
        let at_start = i == 0;
        match c {
            '\n' | '\r' | '\t' => out.push(' '),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\\' | '`' | '*' | '_' | '[' | ']' | '|' | '~' => {
                out.push('\\');
                out.push(c);
            }
            '#' | '-' | '+' if at_start => {
                out.push('\\');
                out.push(c);
            }
            '.' | ')' if leading_digits && !at_start => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() || is_bidi_control(c) => {
                let _ = write!(out, "U+{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
        leading_digits &= c.is_ascii_digit();
    }
    out
}

/// Wire name of a serde enum, e.g. `NEEDS_EVIDENCE`.
pub fn tag<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(s)) => s,
        _ => "?".into(),
    }
}

fn status(status: &ObligationStatus) -> String {
    match status {
        ObligationStatus::Unknown {
            reason_code,
            next_evidence_needed,
        } => format!(
            "UNKNOWN ({}); next: {}",
            md(reason_code),
            md(next_evidence_needed)
        ),
        ObligationStatus::NotApplicable { basis } => format!("NOT\\_APPLICABLE: {}", md(basis)),
        ObligationStatus::Supported => "SUPPORTED".into(),
        ObligationStatus::Violated => "VIOLATED".into(),
    }
}

fn code_ref(r: &CodeRef, links: Option<&ReportCodeLinks>) -> String {
    let place = format!("{}:{}-{}", md(r.path.as_str()), r.start_line, r.end_line);
    match links.and_then(|l| code_link(r, l)) {
        Some(url) => format!("[{place}]({url}) ({}, blob {})", tag(&r.side), r.blob_oid),
        None => format!("{place} ({}, blob {})", tag(&r.side), r.blob_oid),
    }
}

fn list(out: &mut String, items: impl IntoIterator<Item = String>) {
    let mut empty = true;
    for item in items {
        empty = false;
        let _ = writeln!(out, "- {item}");
    }
    if empty {
        out.push_str("- none\n");
    }

    out.push('\n');
}

/// One finding with its location, action and the findings kept in its `also`.
fn finding(out: &mut String, f: &ReportFinding, links: Option<&ReportCodeLinks>) {
    let history = f
        .history_status
        .map(|s| format!(" [{}]", tag(&s)))
        .unwrap_or_default();
    let _ = writeln!(
        out,
        "- **{}** {} {}{history}: {}",
        tag(&f.severity),
        tag(&f.category),
        tag(&f.lifecycle),
        md(&f.title)
    );
    explanation(out, &f.explanation);
    if let Some(link) = f.revision_link.as_ref().filter(|x| x.relation.is_linked()) {
        let mut meta = vec![link.relation.as_str().to_owned()];
        if let Some(rev) = link.prior_review_revision {
            meta.push(format!("rev {rev}"));
        }

        if let Some(title) = link.prior_title.as_deref().filter(|s| !s.is_empty()) {
            meta.push(format!("“{}”", md(title)));
        }

        if let Some(url) = link.prior_comment_url.as_deref() {
            meta.push(format!("[earlier comment]({url})"));
        }

        let reason = md(&link.reason);
        if reason.trim().is_empty() {
            let _ = writeln!(out, "  - prior advice ({})", meta.join(" · "));
        } else {
            let _ = writeln!(out, "  - prior advice ({}): {reason}", meta.join(" · "));
        }
    }

    if let Some(rule) = &f.rule_id {
        let _ = writeln!(out, "  - rule: {}", md(rule));
    }

    for condition in &f.triggering_conditions {
        let _ = writeln!(out, "  - condition: {}", md(condition));
    }
    let _ = writeln!(out, "  - consequence: {}", md(&f.consequence));
    for a in &f.anchors {
        let _ = writeln!(out, "  - at {}", code_ref(&a.reference, links));
        report_markdown::anchor(out, a);
    }
    let _ = writeln!(out, "  - action: {}", md(&f.suggested_action));
    let _ = writeln!(out, "  - validation: {}", md(&f.validation_expectation));
    if let Some(action) = f
        .remediation
        .as_ref()
        .filter(|action| action.as_str() != f.suggested_action)
    {
        let _ = writeln!(out, "  - remediation: {}", md(action));
    }

    for limitation in &f.limitations {
        let _ = writeln!(out, "  - limitation: {}", md(limitation));
    }
    report_markdown::fix(out, f);
    for a in &f.also {
        let _ = writeln!(
            out,
            "  - also: **{}** {}: {}{}",
            tag(&a.severity),
            tag(&a.category),
            md(&a.title),
            a.anchors
                .first()
                .map(|r| format!(" at {}", code_ref(r, links)))
                .unwrap_or_default()
        );
        let _ = writeln!(out, "    - {}", md(&a.explanation));
        for condition in &a.triggering_conditions {
            let _ = writeln!(out, "    - condition: {}", md(condition));
        }
        let _ = writeln!(out, "    - consequence: {}", md(&a.consequence));
    }
}

fn obligation(out: &mut String, ob: &Obligation) {
    let _ = writeln!(
        out,
        "- **{}** v{} ({}, risk {}, applicability {}): {}",
        md(&ob.rule_id),
        ob.rule_version,
        if ob.required { "required" } else { "optional" },
        tag(&ob.risk_level),
        tag(&ob.applicability),
        status(&ob.status)
    );
    let _ = writeln!(out, "  - id: {}", ob.id);
    let _ = writeln!(out, "  - question: {}", md(&ob.question));
    let _ = writeln!(out, "  - acceptance: {}", md(&ob.acceptance_criterion));
    for id in &ob.evidence_ids {
        let _ = writeln!(out, "  - evidence: {id}");
    }
    for l in &ob.limitations {
        let _ = writeln!(out, "  - limitation: {}", md(l));
    }
}

fn evidence(out: &mut String, ev: &Evidence, links: Option<&ReportCodeLinks>) {
    let _ = writeln!(
        out,
        "- {} {} {} {} {} by {} {}",
        ev.id,
        tag(&ev.kind),
        tag(&ev.validity),
        tag(&ev.completeness),
        tag(&ev.trust_class),
        md(&ev.producer.name),
        md(&ev.producer.version)
    );
    for r in &ev.code_refs {
        let _ = writeln!(out, "  - {}", code_ref(r, links));
    }
    for l in &ev.limitations {
        let _ = writeln!(out, "  - limitation: {}", md(l));
    }
}

fn policy(out: &mut String, report: &Report) {
    let p = &report.policy;
    let _ = writeln!(out, "\n## Policy\n");
    let source = match &p.source {
        PolicySource::EngineDefaults => "engine defaults".into(),
        PolicySource::TrustedRef { ref_name, commit } => {
            format!("trusted ref {} at {commit}", md(ref_name))
        }
    };
    let _ = writeln!(out, "- source: {source}");
    let _ = writeln!(out, "- policy snapshot: {}", p.id.0);
    let _ = writeln!(out, "- rules: {}, config: {}", p.rules_hash, p.config_hash);
    out.push_str("\nProvenance:\n\n");
    list(
        out,
        report.policy_review.provenance.iter().map(|v| {
            let hash = v.sha256.as_ref().map(ToString::to_string);
            format!(
                "{}: {} {}",
                tag(&v.layer),
                md(&v.origin),
                hash.as_deref().unwrap_or("")
            )
        }),
    );
    let diff = &report.policy_review.diff;
    out.push_str("Proposed by head, not applied:\n\n");
    list(
        out,
        diff.files
            .iter()
            .map(|f| format!("{} {}", tag(&f.change), md(f.path.as_str())))
            .chain(
                diff.rules
                    .iter()
                    .map(|c| format!("rule {} {}", md(&c.id), tag(&c.change))),
            )
            .chain(diff.head_errors.iter().map(|e| format!("error: {}", md(e)))),
    );
}

/// What a project review covers, and the rules it leaves out; `None` for a change review.
pub(crate) fn project_label(snapshot: &SourceSnapshot) -> Option<String> {
    let scope = snapshot.project.as_ref()?;

    let head = snapshot
        .head_ref
        .as_deref()
        .unwrap_or_else(|| snapshot.head.hex());
    let paths = if scope.paths.is_empty() {
        String::new()
    } else {
        format!(", paths {}", scope.paths.join(", "))
    };
    Some(format!(
        "project review of {}{}: the rules written for changes (MIG-*, EFFECT-*, TEST-INTEGRITY, \
         TF-CHANGE, K8S-ROLLOUT and .sych/rules.yaml) are not applied",
        terminal_line(head),
        terminal_line(&paths)
    ))
}

pub(crate) fn uncommitted_label(kind: SnapshotHeadKind) -> Option<&'static str> {
    match kind {
        SnapshotHeadKind::Committed => None,
        SnapshotHeadKind::Staged => Some("staged changes (uncommitted)"),
        SnapshotHeadKind::Worktree => Some("working tree changes (uncommitted)"),
    }
}

/// Inline Markdown code span: one line, no control/bidi characters, fenced past any backtick run.
pub(super) fn md_code(text: &str) -> String {
    let cleaned = terminal_line(text);
    let longest = cleaned.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let ticks = "`".repeat(longest + 1);
    let pad = cleaned.starts_with('`')
        || cleaned.ends_with('`')
        || (cleaned.starts_with(' ') && cleaned.ends_with(' ') && !cleaned.trim().is_empty());
    if pad {
        format!("{ticks} {cleaned} {ticks}")
    } else {
        format!("{ticks}{cleaned}{ticks}")
    }
}

fn write_markdown_routing(out: &mut String, routing: &sych_core::ReviewRouting) {
    out.push_str("\n## Review depth\n\n");
    let _ = writeln!(out, "- selected mode: `{}`", routing.selected_mode);
    if let Some(req) = routing.requested_mode
        && req != routing.selected_mode
    {
        let _ = writeln!(out, "- requested mode: `{req}`");
    }

    let _ = writeln!(out, "- reason: {}", md(&routing.reason));
    if let Some(branch) = &routing.target_branch {
        let _ = writeln!(out, "- target branch: {}", md_code(branch));
    }

    if let Some(branch) = &routing.head_branch {
        let _ = writeln!(out, "- head branch: {}", md_code(branch));
    }

    if let Some(rule) = &routing.matched_branch_rule {
        let _ = writeln!(out, "- matched branch rule: {}", md_code(rule));
    }

    if !routing.matched_change_classes.is_empty() {
        let classes: Vec<&str> = routing
            .matched_change_classes
            .iter()
            .map(|c| c.as_str())
            .collect();
        let _ = writeln!(out, "- change classes: {}", classes.join(", "));
    }

    if let Some(b) = &routing.effective_budget {
        let mut caps = Vec::new();
        if let Some(cost) = b.max_cost_micro_usd {
            caps.push(format!("max_cost {} micro-USD", cost.0));
        }

        if let Some(n) = b.max_attempts {
            caps.push(format!("max_attempts {n}"));
        }

        if let Some(n) = b.max_input_tokens {
            caps.push(format!("max_input_tokens {n}"));
        }

        if let Some(n) = b.max_output_tokens {
            caps.push(format!("max_output_tokens {n}"));
        }

        if let Some(s) = b.active_deadline_seconds {
            caps.push(format!("active_deadline_seconds {s}"));
        }

        if !caps.is_empty() {
            let _ = writeln!(out, "- effective budget: {}", caps.join(", "));
        }
    }

    out.push_str("- skipped checks:\n");
    if routing.skipped_checks.is_empty() {
        out.push_str("  - none\n");
    } else {
        for skip in &routing.skipped_checks {
            let tag_str = if skip.degraded { " [degraded]" } else { "" };
            let _ = writeln!(
                out,
                "  - {}{tag_str}: {}",
                md_code(&skip.check),
                md(&skip.reason)
            );
        }
    }
}

fn write_markdown_target(out: &mut String, target: Option<&ReviewTarget>) {
    let Some(target) = target else {
        return;
    };
    match safe_http_url(&target.url) {
        Some(url) => {
            let _ = writeln!(out, "- target: [{}]({url})", md(&target.url));
        }
        None => {
            let _ = writeln!(out, "- target: {}", md(&target.url));
        }
    }
    if let Some(pr) = target.pull_request {
        let status_label = match target.pull_request_status {
            Some(PullRequestStatus::Open) => "open",
            Some(PullRequestStatus::Closed) => "closed",
            Some(PullRequestStatus::Merged) => "merged",
            None => "unknown",
        };
        let fork_note = if target.fork { ", fork head" } else { "" };
        // `!` opens Markdown image syntax only before `[`.
        let sigil = match target.request_sigil() {
            '#' => "\\#",
            _ => "!",
        };
        let _ = writeln!(
            out,
            "- {}: {sigil}{pr} (**{status_label}**{fork_note})",
            target.request_noun()
        );
    }
}

fn snapshot_section(out: &mut String, snapshot: Option<&SourceSnapshot>) {
    let _ = writeln!(out, "\n## Snapshot\n");
    if let Some(s) = snapshot {
        let _ = writeln!(out, "- repository: {}", md(&s.repository));
        let _ = writeln!(
            out,
            "- target: {} at {}",
            md(s.target_ref.as_deref().unwrap_or("?")),
            s.target_tip
        );
        match project_label(s) {
            Some(label) => {
                let _ = writeln!(out, "- scope: {}", md(&label));
            }
            None => {
                let _ = writeln!(out, "- diff base: {} ({})", s.diff_base, tag(&s.comparison));
            }
        }
        let _ = writeln!(out, "- head: {}", s.head);
        if let Some(label) = uncommitted_label(s.head_kind) {
            let _ = writeln!(out, "- head source: {label}");
        }

        let _ = writeln!(out, "- snapshot: {}", s.id.0);
    } else {
        let _ = writeln!(
            out,
            "- unavailable: the source snapshot is past its retention"
        );
    }
}

fn write_markdown_history(out: &mut String, history: &ProjectHistory) {
    out.push_str("\n## Project history\n\n");
    let Some(compared) = history.compared_run_id else {
        out.push_str("- first project review: no earlier project review in the store to compare\n");
        return;
    };
    let _ = writeln!(out, "- compared run: {compared}");
    if let Some(head) = &history.compared_head {
        let _ = writeln!(out, "- compared head: {head}");
    }

    if let Some(at) = history.compared_at {
        let _ = writeln!(out, "- compared at: {at}");
    }

    match history.compared_paths.as_deref() {
        Some(paths) if !paths.is_empty() => {
            let _ = writeln!(out, "- compared paths: {}", md(&paths.join(", ")));
        }
        Some(_) => {}
        None => {
            out.push_str("- compared paths: unknown (snapshot expired)\n");
        }
    }

    let c = &history.counts;
    let _ = writeln!(
        out,
        "- counts: {} NEW, {} REMAINING, {} FIXED, {} NOT\\_COMPARABLE",
        c.new, c.remaining, c.fixed, c.not_comparable
    );
    let format_item = |item: &HistoryFinding| {
        let place = item.path.as_ref().map(|p| match item.line {
            Some(line) => format!(" at {}:{line}", md(p.as_str())),
            None => format!(" at {}", md(p.as_str())),
        });
        let reason = item
            .reason
            .as_deref()
            .map(|r| format!(" — {}", md(r)))
            .unwrap_or_default();
        format!(
            "**{}** {}: {}{}{reason}",
            tag(&item.severity),
            tag(&item.category),
            md(&item.title),
            place.unwrap_or_default()
        )
    };
    for (heading, items) in [
        ("New", &history.new),
        ("Remaining", &history.remaining),
        ("Fixed", &history.fixed),
        ("Not comparable", &history.not_comparable),
    ] {
        let _ = writeln!(out, "\n### {heading}\n");
        list(out, items.iter().map(format_item));
    }
}

fn write_markdown_depth_line(out: &mut String, routing: &sych_core::ReviewRouting) {
    match routing.requested_mode {
        Some(req) if req != routing.selected_mode => {
            let _ = writeln!(
                out,
                "- review depth: **{}** (requested {}) — {}",
                routing.selected_mode,
                req,
                md(&routing.reason)
            );
        }
        _ => {
            let _ = writeln!(
                out,
                "- review depth: **{}** — {}",
                routing.selected_mode,
                md(&routing.reason)
            );
        }
    }
}

pub fn markdown(report: &Report, view: &ReportView) -> String {
    let r = &report.review_result;
    let links = view.header.code_links.as_ref();
    let mut out = String::new();
    let _ = writeln!(out, "# Sych review\n");
    write_markdown_target(&mut out, view.header.target.as_ref());

    let _ = writeln!(out, "- recommendation: **{}**", tag(&r.recommendation));
    let _ = writeln!(out, "- coverage: **{}**", tag(&r.coverage));
    let _ = writeln!(out, "- execution outcome: {}", tag(&r.execution_outcome));
    if let Some(routing) = &r.routing {
        write_markdown_depth_line(&mut out, routing);
    }

    let _ = writeln!(
        out,
        "- run: {} (revision {}), result: {}, created {}",
        r.run_id, r.review_revision, r.result_id, r.created_at
    );
    if let Some(routing) = &r.routing {
        write_markdown_routing(&mut out, routing);
    }

    if let Some(history) = &view.project_history {
        write_markdown_history(&mut out, history);
    }

    if let Some(project_meta) = &view.project_review {
        write_markdown_project(&mut out, project_meta, &r.findings);
    }

    snapshot_section(&mut out, report.snapshot.as_ref());
    policy(&mut out, report);
    let _ = writeln!(out, "## Scope (revision {})\n", r.scope_manifest.revision);
    list(
        &mut out,
        r.scope_manifest.units.iter().map(|u| {
            let paths: Vec<String> = u.paths.iter().map(|p| md(p.as_str())).collect();
            format!("{}: {}", md(&u.title), paths.join(", "))
        }),
    );
    out.push_str("## Obligations\n\n");
    for ob in &r.obligations {
        obligation(&mut out, ob);
    }
    if r.obligations.is_empty() {
        out.push_str("- none\n");
    }

    out.push_str("\n## Findings\n\n");
    for count in &view.header.counts {
        let _ = writeln!(
            out,
            "- {} {}: {}",
            tag(&count.severity),
            tag(&count.category),
            count.count
        );
    }
    if !view.header.counts.is_empty() {
        out.push('\n');
    }

    for f in &view.findings {
        finding(&mut out, f, links);
    }
    if view.findings.is_empty() {
        out.push_str("- none\n");
    }

    architecture(&mut out, &report.architecture_facts);
    db_schema(&mut out, &report.db_schema_facts);
    error_contracts(&mut out, report.error_contract_facts.as_ref());
    deploy_context(&mut out, report.deploy_context_facts.as_ref());
    business_invariants(&mut out, report, view);
    runtime_observations(
        &mut out,
        &report.runtime_comparisons,
        &report.runtime_decisions,
    );
    kept_checks_markdown(&mut out, &r.kept_check_results);
    if let Some(req) = &view.requirements_check {
        write_markdown_requirements(&mut out, req, links);
    }

    ci_evidence(&mut out, &report.ci_facts, &report.ci_checks);
    out.push_str("\n## Gaps\n\n");
    list(
        &mut out,
        r.excluded_or_unreviewed
            .iter()
            .map(|g| format!("{}: {}", md(g.path.as_str()), md(&g.reason)))
            .chain(r.unresolved_questions.iter().map(|q| md(q))),
    );
    out.push_str("## Evidence\n\n");
    for ev in &report.evidence {
        evidence(&mut out, ev, links);
    }
    if report.evidence.is_empty() {
        out.push_str("- none\n");
    }

    usage(&mut out, &r.usage_summary);
    let adapters: Vec<String> = r.provenance.model_adapters.iter().map(|a| md(a)).collect();
    let _ = writeln!(
        out,
        "- engine {}, model adapters: {}",
        md(&r.provenance.engine_version),
        adapters.join(", ")
    );
    out
}

fn usage(out: &mut String, u: &UsageSummary) {
    out.push_str("\n## Usage\n\n");
    let _ = writeln!(
        out,
        "- model attempts: {}, tokens in/out: {}/{} (reasoning {} of output), attempts with unreported tokens: {}",
        u.model_attempts,
        u.input_tokens,
        u.output_tokens,
        u.reasoning_tokens,
        u.unknown_usage_attempts
    );
    let _ = writeln!(
        out,
        "- known cost: {} micro-USD, attempts with unknown cost: {}, list-price estimate: {} micro-USD",
        u.cost.known.0, u.cost.unknown_cost_attempts, u.cost.reference_estimate.0
    );
    if u.reused_calls > 0 {
        let _ = writeln!(
            out,
            "- reused answers of an earlier run: {}, which cost {} micro-USD when made",
            u.reused_calls, u.saved.0
        );
    }

    for route in &u.routes {
        let _ = write!(
            out,
            "- route {}: {}, {}, {} attempts",
            md(&format!("{}:{}", route.profile, route.model)),
            tag(&route.billing),
            tag(&route.enforcement),
            route.attempts
        );
        if route.quota_attempts > 0 {
            let _ = write!(
                out,
                ", {} on included quota (remaining quota not reported)",
                route.quota_attempts
            );
        }

        if let Some(fee) = &route.fixed_fee {
            let _ = write!(
                out,
                ", fixed fee {} micro-USD for {}, {} allocated to the model pool once per month",
                fee.amount.0, fee.period, fee.allocated.0
            );
        }

        out.push('\n');
    }
}

/// One obligation with the evidence it cites and the findings it produced.
#[derive(Serialize)]
pub struct Explanation<'a> {
    pub run_id: String,
    pub obligation: &'a Obligation,
    pub evidence: Vec<&'a Evidence>,
    /// Verification packets built for this obligation.
    pub context: Vec<&'a EvidencePacket>,
    pub findings: Vec<&'a sych_core::Finding>,
}

impl<'a> Explanation<'a> {
    pub fn new(report: &'a Report, obligation: &'a Obligation) -> Self {
        let r = &report.review_result;
        Self {
            run_id: r.run_id.to_string(),
            obligation,
            evidence: report
                .evidence
                .iter()
                .filter(|e| obligation.evidence_ids.contains(&e.id))
                .collect(),
            context: report
                .context_packets
                .iter()
                .filter(|p| p.request.obligation_id == Some(obligation.id))
                .collect(),
            findings: r
                .findings
                .iter()
                .filter(|f| f.obligation_ids.contains(&obligation.id))
                .collect(),
        }
    }

    pub fn markdown(&self) -> String {
        let mut out = format!("# Obligation {}\n\n", md(&self.obligation.rule_id));
        obligation(&mut out, self.obligation);
        out.push_str("\n## Evidence\n\n");
        for ev in &self.evidence {
            evidence(&mut out, ev, None);
        }
        if self.evidence.is_empty() {
            out.push_str("- none cited\n");
        }

        out.push_str("\n## Context\n\n");
        for packet in &self.context {
            context(&mut out, packet);
        }
        if self.context.is_empty() {
            out.push_str("- no packet\n");
        }

        out.push_str("\n## Findings\n\n");
        list(
            &mut out,
            self.findings
                .iter()
                .map(|f| format!("{} {}: {}", f.id, tag(&f.severity), md(&f.title))),
        );
        out
    }
}

fn context(out: &mut String, packet: &EvidencePacket) {
    let u = packet.usage;
    let _ = writeln!(
        out,
        "- {} · {} tokens of {} · {} files · {} semantic items",
        tag(&packet.resolution),
        u.tokens,
        packet.request.remaining_budget,
        u.files,
        u.semantic_items
    );
    for f in &packet.fragments {
        let r = &f.code_ref;
        let reasons: Vec<String> = f.reason_selected.iter().map(|s| md(s)).collect();
        let _ = writeln!(
            out,
            "  - {} `{}:{}-{}` ({}): {}",
            tag(&f.priority),
            md(r.path.as_str()),
            r.start_line,
            r.end_line,
            tag(&r.side),
            reasons.join("; ")
        );
    }
    for e in &packet.excluded {
        let r = &e.code_ref;
        let _ = writeln!(
            out,
            "  - excluded `{}:{}-{}`: {}",
            md(r.path.as_str()),
            r.start_line,
            r.end_line,
            md(&e.reason)
        );
    }
    for gap in &packet.gaps {
        let _ = writeln!(out, "  - gap: {}", md(gap));
    }
}

#[cfg(test)]
mod tests {
    use super::{json, md};

    #[test]
    fn markdown_text_cannot_inject_html_markup_or_terminal_codes() {
        let hostile = "<img src=x>\n# [x](javascript:1) *b* \u{1b}[31m\u{9b}2J\u{202e}";
        let escaped = md(hostile);
        assert!(!escaped.contains('<') && !escaped.contains('\n'));
        assert!(!escaped.chars().any(|c| c.is_control() || c == '\u{202e}'));
        assert!(escaped.contains("\\[x\\](javascript:1)") && escaped.contains("\\*b\\*"));
        assert_eq!(md("# h"), "\\# h");
        assert_eq!(md("12. item - a-b"), "12\\. item - a-b");
    }

    #[test]
    fn json_escapes_c1_and_bidi_controls_and_stays_valid() {
        let text = json(&"a\u{1b}b\u{9b}c\u{202e}d").expect("json");
        assert_eq!(text, "\"a\\u001bb\\u009bc\\u202ed\"\n");
        let back: String = serde_json::from_str(&text).expect("valid json");
        assert_eq!(back, "a\u{1b}b\u{9b}c\u{202e}d");
    }
}
