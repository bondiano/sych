//! Deterministic evaluation of `.sych/rules.yaml` `check:` matchers before model passes.
//!
//! Invariant rules emit three-valued [`Assessment`]s backed by [`Evidence`]: `VIOLATED` when a
//! concrete violation is observed, `SUPPORTED` only when the underlying SCIP index, effect ledger
//! or syntax parse is complete for the rule's scope, and `UNKNOWN` with a concrete reason code
//! whenever partial indexing, unresolved effects or unreadable blobs prevent a proof of absence.
//! Preference rules emit `NIT` or `IMPROVEMENT` [`Finding`]s capped at [`Severity::Low`] with
//! [`Support::Preference`].

mod companion_checks;
mod effect_checks;
mod effect_shapes;
mod forbid_edge_checks;
mod output;
mod scip_checks;
mod semantic_symbols;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::architecture::Model;
use crate::config::{RuleCheck, SyntaxCheck};
use crate::{
    Assessment, BackendStatus, CodeRef, Completeness, DiffManifest, Evidence, EvidenceKind,
    FileChange, Finding, Language, NOT_ASSESSED, ObligationStatus, PlannedObligation,
    PlannedPreference, RepoPath, ReviewLanguage, ReviewPlan, ReviewUnitId, RunFacts,
    SnapshotReader, SourceSide, SourceSnapshot, Timestamp,
};
use output::{EvidenceSpec, dedup_violations, make_evidence, preference_findings};
pub use scip_checks::symbol_matches;

/// One resolved SCIP symbol occurrence on `HEAD` in a changed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolUse {
    pub path: RepoPath,
    /// 1-based line on `HEAD`.
    pub line: u32,
    /// 0-based byte column of the root identifier on `line`, when known.
    pub col: Option<u32>,
    /// Whether the occurrence lies inside a changed import, changed construct or changed hunk.
    pub in_changed_construct: bool,
    /// Normalized candidate spellings of the resolved symbol (e.g. `std::env::var`, `os/exec.Command`).
    pub candidates: Vec<String>,
}

/// SCIP index model and completeness metadata for one touched project on `HEAD`.
#[derive(Debug)]
pub struct ScipProject {
    pub language: Language,
    /// Project root directory relative to the repository, `""` for root.
    pub project: String,
    pub status: BackendStatus,
    pub limitations: Vec<String>,
    pub model: Option<Model>,
    /// Repository-relative paths present in the SCIP index documents.
    pub indexed_paths: BTreeSet<String>,
    pub unparsed: Vec<String>,
    pub unresolved: usize,
    pub unknowns: Vec<String>,
    pub symbol_uses: Vec<SymbolUse>,
    /// `(path, 1-based line, 0-based byte col)` of occurrences SCIP resolved as `local `.
    pub local_positions: BTreeSet<(RepoPath, u32, u32)>,
    /// `(path, 1-based line, identifier)` of unresolved member/call targets in changed constructs.
    pub unresolved_calls: Vec<(RepoPath, u32, String)>,
}

/// AST-extracted imports and import-aliased symbol references in changed constructs of one `HEAD` file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AstFileSymbols {
    pub parsed: bool,
    pub parse_error: Option<String>,
    pub uses: Vec<SymbolUse>,
    /// `(1-based start_line, 1-based end_line)` of function, method and item constructs in the file.
    pub construct_spans: Vec<(u32, u32)>,
}

/// Pinned `HEAD` facts collected by adapters for deterministic `RuleCheck` matchers.
#[derive(Debug, Default)]
pub struct RuleCheckFacts {
    pub scip_projects: Vec<ScipProject>,
    pub ast_symbols: BTreeMap<RepoPath, AstFileSymbols>,
    /// `blank_line_after_if` 1-based violation lines (or parse/read error) per `.rs` `HEAD` path.
    pub blank_line_after_if: BTreeMap<RepoPath, Result<Vec<u32>, String>>,
}

/// Deterministic assessments, preference findings and derived evidence produced before model passes.
#[derive(Debug, Default)]
pub struct RuleChecksOutput {
    pub assessments: Vec<Assessment>,
    pub findings: Vec<Finding>,
    pub evidence: Vec<Evidence>,
    /// Non-blocking unresolved questions when a preference `check:` could not evaluate in full.
    pub questions: Vec<String>,
}

/// Internal three-valued outcome of evaluating one matcher over a rule's matched scope.
pub(super) enum EvalOutcome {
    Violated {
        violations: Vec<(CodeRef, String)>,
        limitations: Vec<String>,
    },
    Supported {
        inspected_refs: Vec<CodeRef>,
    },
    Unknown {
        reason_code: String,
        next_evidence_needed: String,
        limitations: Vec<String>,
    },
    NotApplicable {
        basis: String,
    },
}

pub(super) struct Scope<'a> {
    pub unit_paths: BTreeSet<RepoPath>,
    pub linked_paths: BTreeSet<RepoPath>,
    pub head_files: Vec<&'a FileChange>,
    pub unreviewed: Vec<(RepoPath, String)>,
    pub diff_omissions: &'a [String],
}

impl<'a> Scope<'a> {
    fn of(
        unit_ids: &'a [ReviewUnitId],
        linked: &'a [RepoPath],
        plan: &'a ReviewPlan,
        manifest: &'a DiffManifest,
    ) -> Self {
        let unit_paths: BTreeSet<RepoPath> = plan
            .scope
            .units
            .iter()
            .filter(|u| unit_ids.contains(&u.id))
            .flat_map(|u| u.paths.iter().cloned())
            .collect();
        let linked_paths: BTreeSet<RepoPath> = linked.iter().cloned().collect();
        let head_files = manifest
            .files
            .iter()
            .filter(|f| !f.hidden())
            .filter(|f| {
                f.new
                    .as_ref()
                    .or(f.old.as_ref())
                    .is_some_and(|s| unit_paths.contains(&s.path))
            })
            .collect();
        let unreviewed = plan
            .unreviewed
            .iter()
            .filter(|g| unit_paths.contains(&g.path) || linked_paths.contains(&g.path))
            .map(|g| (g.path.clone(), g.reason.clone()))
            .collect();
        Self {
            unit_paths,
            linked_paths,
            head_files,
            unreviewed,
            diff_omissions: &plan.omissions,
        }
    }

    pub(super) fn contains_edge_path(&self, path: &RepoPath) -> bool {
        self.unit_paths.contains(path) || self.linked_paths.contains(path)
    }

    pub(super) fn scope_gap(&self) -> Option<(String, String, Vec<String>)> {
        if let Some((path, reason)) = self.unreviewed.first() {
            let code = reason
                .split(':')
                .next()
                .unwrap_or("UNREVIEWED_FILE")
                .trim()
                .to_owned();
            return Some((
                code,
                format!("readable content for `{path}`"),
                self.unreviewed
                    .iter()
                    .map(|(p, r)| format!("{p}: {r}"))
                    .collect(),
            ));
        }

        if !self.diff_omissions.is_empty() {
            return Some((
                "DIFF_INCOMPLETE".into(),
                "complete diff without omissions".into(),
                self.diff_omissions.to_vec(),
            ));
        }

        None
    }
}

pub(super) fn head_ref(
    reader: &dyn SnapshotReader,
    path: &RepoPath,
    start: u32,
    end: u32,
) -> Option<CodeRef> {
    reader.code_ref(SourceSide::Head, path, start, end).ok()
}

fn is_rust_path(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
}

fn eval_syntax(
    rule: SyntaxCheck,
    scope: &Scope<'_>,
    check_facts: &RuleCheckFacts,
    reader: &dyn SnapshotReader,
) -> EvalOutcome {
    match rule {
        SyntaxCheck::BlankLineAfterIf => {
            let mut violations = Vec::new();
            let mut inspected = Vec::new();
            let mut parse_errors = Vec::new();
            let mut rust_files = 0usize;

            for file in &scope.head_files {
                let Some(side) = file.side(SourceSide::Head) else {
                    continue;
                };
                if !is_rust_path(side.path.as_str()) {
                    continue;
                }

                rust_files += 1;
                match check_facts.blank_line_after_if.get(&side.path) {
                    Some(Ok(lines)) => {
                        if let Some(r) = head_ref(reader, &side.path, 1, 1) {
                            inspected.push(r);
                        }

                        for &line in lines {
                            if let Some(code_ref) = head_ref(reader, &side.path, line, line) {
                                violations.push((
                                    code_ref,
                                    format!(
                                        "`if` statement ending at {}:{} has no blank line before the next statement",
                                        side.path, line
                                    ),
                                ));
                            }
                        }
                    }
                    Some(Err(err)) => {
                        parse_errors.push(format!("{}: {err}", side.path));
                    }
                    None => {
                        parse_errors.push(format!("{}: syntax check did not run", side.path));
                    }
                }
            }

            if !violations.is_empty() {
                return EvalOutcome::Violated {
                    violations,
                    limitations: parse_errors,
                };
            }

            if let Some((code, next, limits)) = scope.scope_gap() {
                return EvalOutcome::Unknown {
                    reason_code: code,
                    next_evidence_needed: next,
                    limitations: limits,
                };
            }

            if !parse_errors.is_empty() {
                return EvalOutcome::Unknown {
                    reason_code: "SYNTAX_PARSE_FAILED".into(),
                    next_evidence_needed: "valid Rust syntax for every changed `.rs` file in scope"
                        .into(),
                    limitations: parse_errors,
                };
            }

            if rust_files == 0 {
                return EvalOutcome::NotApplicable {
                    basis: "no changed Rust `.rs` files on HEAD in the matched scope".into(),
                };
            }

            EvalOutcome::Supported {
                inspected_refs: inspected,
            }
        }
    }
}

fn evaluate_one(
    check: &RuleCheck,
    scope: &Scope<'_>,
    facts: &RunFacts,
    check_facts: &RuleCheckFacts,
    reader: &dyn SnapshotReader,
) -> EvalOutcome {
    match check {
        RuleCheck::ForbidEdge { from, to } => {
            forbid_edge_checks::eval_forbid_edge(from, to, scope, facts, check_facts, reader)
        }
        RuleCheck::ForbidSymbol { languages, symbols } => {
            scip_checks::eval_forbid_symbol(languages, symbols, scope, facts, check_facts, reader)
        }
        RuleCheck::Effect { rule } => effect_checks::eval_effect(rule, scope, facts, reader),
        RuleCheck::Syntax { rule } => eval_syntax(*rule, scope, check_facts, reader),
    }
}

fn pick_evidence_kind(acceptable: &[EvidenceKind], check: &RuleCheck) -> EvidenceKind {
    let preferred = match check {
        RuleCheck::ForbidEdge { .. } | RuleCheck::ForbidSymbol { .. } => EvidenceKind::Semantic,
        RuleCheck::Effect { .. } | RuleCheck::Syntax { .. } => EvidenceKind::Static,
    };
    if acceptable.is_empty() || acceptable.contains(&preferred) {
        return preferred;
    }

    for candidate in [
        EvidenceKind::Static,
        EvidenceKind::Semantic,
        EvidenceKind::Source,
    ] {
        if acceptable.contains(&candidate) {
            return candidate;
        }
    }

    preferred
}

fn needs_deterministic_eval(planned: &PlannedObligation) -> bool {
    planned.check.is_some()
        && matches!(
            &planned.obligation.status,
            ObligationStatus::Unknown { reason_code, .. } if reason_code == NOT_ASSESSED
        )
}

/// Inputs for deterministic `RuleCheck` evaluation before model passes.
pub struct RuleChecksInput<'a> {
    pub snapshot: &'a SourceSnapshot,
    pub manifest: &'a DiffManifest,
    pub plan: &'a ReviewPlan,
    pub facts: &'a RunFacts,
    pub check_facts: &'a RuleCheckFacts,
    pub reader: &'a dyn SnapshotReader,
    pub language: ReviewLanguage,
    pub now: Timestamp,
}

fn push_evidenced_assessment(
    input: &RuleChecksInput<'_>,
    spec: EvidenceSpec<'_>,
    status: ObligationStatus,
    out: &mut RuleChecksOutput,
) {
    let rule_id = spec.rule_id.to_owned();
    let limitations = spec.limitations.clone();
    let triggering_conditions = spec.conditions.clone();
    if let Some(ev) = make_evidence(input.snapshot, spec, input.now) {
        let ev_id = ev.id;
        out.evidence.push(ev);
        out.assessments.push(Assessment {
            rule_id,
            status,
            evidence_ids: vec![ev_id],
            limitations,
            triggering_conditions,
        });
    }
}

fn evaluate_obligation(
    input: &RuleChecksInput<'_>,
    planned: &PlannedObligation,
    out: &mut RuleChecksOutput,
) {
    let Some(check) = &planned.check else {
        return;
    };
    let ob = &planned.obligation;
    let scope = Scope::of(
        &ob.review_unit_ids,
        &planned.linked_paths,
        input.plan,
        input.manifest,
    );
    let kind = pick_evidence_kind(&ob.acceptable_evidence_kinds, check);
    match evaluate_one(check, &scope, input.facts, input.check_facts, input.reader) {
        EvalOutcome::Violated {
            violations,
            limitations,
        } => {
            let (code_refs, conditions) = dedup_violations(violations);
            let completeness = if limitations.is_empty() && scope.scope_gap().is_none() {
                Completeness::CompleteForQuery
            } else {
                Completeness::Partial
            };
            let spec = EvidenceSpec {
                rule_id: &ob.rule_id,
                rule_version: ob.rule_version,
                kind,
                completeness,
                status_label: "VIOLATED",
                code_refs,
                conditions,
                limitations,
            };
            push_evidenced_assessment(input, spec, ObligationStatus::Violated, out);
        }
        EvalOutcome::Supported { inspected_refs } => {
            let spec = EvidenceSpec {
                rule_id: &ob.rule_id,
                rule_version: ob.rule_version,
                kind,
                completeness: Completeness::CompleteForQuery,
                status_label: "SUPPORTED",
                code_refs: inspected_refs,
                conditions: Vec::new(),
                limitations: Vec::new(),
            };
            push_evidenced_assessment(input, spec, ObligationStatus::Supported, out);
        }
        EvalOutcome::Unknown {
            reason_code,
            next_evidence_needed,
            limitations,
        } => {
            out.assessments.push(Assessment {
                rule_id: ob.rule_id.clone(),
                status: ObligationStatus::Unknown {
                    reason_code,
                    next_evidence_needed,
                },
                evidence_ids: Vec::new(),
                limitations,
                triggering_conditions: Vec::new(),
            });
        }
        EvalOutcome::NotApplicable { basis } => {
            let spec = EvidenceSpec {
                rule_id: &ob.rule_id,
                rule_version: ob.rule_version,
                kind,
                completeness: Completeness::CompleteForQuery,
                status_label: "NOT_APPLICABLE",
                code_refs: Vec::new(),
                conditions: Vec::new(),
                limitations: Vec::new(),
            };
            push_evidenced_assessment(input, spec, ObligationStatus::NotApplicable { basis }, out);
        }
    }
}

fn evaluate_preference(
    input: &RuleChecksInput<'_>,
    pref: &PlannedPreference,
    out: &mut RuleChecksOutput,
) {
    let Some(check) = &pref.check else {
        return;
    };
    let scope = Scope::of(
        &pref.review_unit_ids,
        &pref.linked_paths,
        input.plan,
        input.manifest,
    );
    match evaluate_one(check, &scope, input.facts, input.check_facts, input.reader) {
        EvalOutcome::Violated {
            violations,
            limitations,
        } => {
            if !limitations.is_empty() {
                out.questions.push(format!(
                    "{}: partial; {}",
                    pref.rule_id,
                    limitations.join("; ")
                ));
            }

            let (code_refs, conditions) = dedup_violations(violations.clone());
            let mut ev_ids = Vec::new();
            if let Some(ev) = make_evidence(
                input.snapshot,
                EvidenceSpec {
                    rule_id: &pref.rule_id,
                    rule_version: pref.rule_version,
                    kind: pick_evidence_kind(&[], check),
                    completeness: Completeness::Partial,
                    status_label: "PREFERENCE_MATCHED",
                    code_refs,
                    conditions,
                    limitations: limitations.clone(),
                },
                input.now,
            ) {
                ev_ids.push(ev.id);
                out.evidence.push(ev);
            }

            out.findings.extend(preference_findings(
                pref,
                check,
                violations,
                &limitations,
                &ev_ids,
                input.language,
            ));
        }
        EvalOutcome::Unknown {
            reason_code,
            next_evidence_needed,
            limitations,
        } => {
            let detail = if limitations.is_empty() {
                format!(
                    "{}: {reason_code}; next: {next_evidence_needed}",
                    pref.rule_id
                )
            } else {
                format!(
                    "{}: {reason_code}; next: {next_evidence_needed} ({})",
                    pref.rule_id,
                    limitations.join("; ")
                )
            };
            out.questions.push(detail);
        }
        EvalOutcome::Supported { .. } | EvalOutcome::NotApplicable { .. } => {}
    }
}

/// Evaluates all `check: Some(...)` invariant obligations and preference rules deterministically.
pub fn evaluate_rule_checks(input: &RuleChecksInput<'_>) -> RuleChecksOutput {
    let mut out = RuleChecksOutput::default();
    for planned in input
        .plan
        .obligations
        .iter()
        .filter(|o| needs_deterministic_eval(o))
    {
        evaluate_obligation(input, planned, &mut out);
    }

    for pref in &input.plan.preferences {
        evaluate_preference(input, pref, &mut out);
    }

    out
}
