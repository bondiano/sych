//! Deterministic `forbid_symbol` evaluation over SCIP, semantic and AST facts.

use crate::broker::UNRESOLVED_IMPORT;
use crate::{
    BackendStatus, CodeRef, Language, RepoPath, RunFacts, SnapshotReader, SourceSide, SyntaxKind,
    glob_match, source_language,
};

use super::forbid_edge_checks::{covering_project, scip_completeness_gap};
use super::semantic_symbols::semantic_symbol_forms;
use super::{AstFileSymbols, EvalOutcome, RuleCheckFacts, Scope, head_ref};

fn path_matches_language(path: &str, selector: &str) -> bool {
    let Some(ext) = path.rsplit_once('.').map(|(_, ext)| ext) else {
        return false;
    };
    match selector {
        "rust" => ext == "rs",
        "go" => ext == "go",
        "typescript" => matches!(ext, "ts" | "tsx" | "mts" | "cts"),
        "javascript" => matches!(ext, "js" | "jsx" | "mjs" | "cjs"),
        "python" => matches!(ext, "py" | "pyi"),
        _ => false,
    }
}

fn normalize_symbol(raw: &str) -> String {
    raw.trim().replace("::", "/").replace('.', "/")
}

/// Exact or glob symbol match over canonical `/`-separated segments (e.g. `std::env::var`,
/// `os/exec.*`, `node:child_process.execSync`, `subprocess.**`).
pub fn symbol_matches(candidate: &str, patterns: &[String]) -> bool {
    let cand = normalize_symbol(candidate);
    let cand_bare = cand.strip_prefix("node:");
    patterns.iter().any(|p| {
        let pat = normalize_symbol(p);
        if glob_match(&pat, &cand) {
            return true;
        }

        if let Some((pkg, rest)) = p.trim().split_once("::") {
            let ident = pkg.replace('-', "_");
            if ident != pkg && glob_match(&normalize_symbol(&format!("{ident}::{rest}")), &cand) {
                return true;
            }
        }

        if let Some(bare) = cand_bare
            && glob_match(&pat, bare)
        {
            return true;
        }

        false
    })
}

fn intersects(start: u32, end: u32, ranges: &[(u32, u32)]) -> bool {
    ranges.iter().any(|&(s, e)| s <= end && start <= e)
}

fn fact_in_changed_construct(
    fact: &crate::SyntaxFact,
    path: &RepoPath,
    changed_ranges: &[(u32, u32)],
    ast_file: Option<&AstFileSymbols>,
    facts: &RunFacts,
) -> bool {
    let (start, end) = (fact.code_ref.start_line, fact.code_ref.end_line);
    if fact.in_change || intersects(start, end, changed_ranges) {
        return true;
    }

    if let Some(ast) = ast_file.filter(|a| a.parsed) {
        let mut enclosed = false;
        for &(cs, ce) in &ast.construct_spans {
            if cs <= start && end <= ce {
                enclosed = true;
                if intersects(cs, ce, changed_ranges) {
                    return true;
                }
            }
        }
        return !enclosed;
    }

    let Some(sym) = fact.symbol.as_deref() else {
        return true;
    };
    facts
        .syntax
        .iter()
        .filter(|d| d.side == SourceSide::Head)
        .flat_map(|d| &d.facts)
        .any(|f| {
            &f.code_ref.path == path
                && f.symbol.as_deref() == Some(sym)
                && (f.in_change
                    || intersects(f.code_ref.start_line, f.code_ref.end_line, changed_ranges))
        })
        || facts
            .semantic
            .iter()
            .filter(|s| s.side == SourceSide::Head)
            .flat_map(|s| &s.symbols)
            .any(|s| {
                &s.definition.path == path
                    && s.name == sym
                    && intersects(
                        s.definition.start_line,
                        s.definition.end_line,
                        changed_ranges,
                    )
            })
}

fn unseen_forbid_symbol_gaps(
    path: &RepoPath,
    changed_ranges: &[(u32, u32)],
    ast_file: Option<&AstFileSymbols>,
    facts: &RunFacts,
) -> Vec<String> {
    let mut out = Vec::new();
    for doc in facts.syntax.iter().filter(|d| d.side == SourceSide::Head) {
        for lim in &doc.limitations {
            if lim
                .strip_prefix(path.as_str())
                .is_some_and(|rest| rest.starts_with(':'))
                && !out.contains(lim)
            {
                out.push(lim.clone());
            }
        }

        for fact in doc.facts.iter().filter(|f| &f.code_ref.path == path) {
            if fact.kind == SyntaxKind::Import && fact.subject.as_deref() == Some(UNRESOLVED_IMPORT)
            {
                let gap = format!(
                    "IMPORT_UNRESOLVED: {}:{} ({})",
                    path, fact.code_ref.start_line, fact.detail
                );
                if !out.contains(&gap) {
                    out.push(gap);
                }

                continue;
            }

            if !fact_in_changed_construct(fact, path, changed_ranges, ast_file, facts) {
                continue;
            }

            let gap = match fact.kind {
                SyntaxKind::InactiveCfg => Some(format!(
                    "CFG_INACTIVE: {}:{} ({})",
                    path, fact.code_ref.start_line, fact.detail
                )),
                SyntaxKind::UnexpandedMacro => Some(format!(
                    "MACRO_UNEXPANDED: {}:{} ({})",
                    path, fact.code_ref.start_line, fact.detail
                )),
                SyntaxKind::DynamicDispatch
                | SyntaxKind::MonkeyPatch
                | SyntaxKind::RuntimeRegistration => Some(format!(
                    "DYNAMIC_UNRESOLVED: {}:{} ({})",
                    path, fact.code_ref.start_line, fact.detail
                )),
                SyntaxKind::InterfaceCall => Some(format!(
                    "INTERFACE_DISPATCH: {}:{} ({})",
                    path, fact.code_ref.start_line, fact.detail
                )),
                _ => None,
            };
            if let Some(g) = gap
                && !out.contains(&g)
            {
                out.push(g);
            }
        }
    }
    out
}

fn check_semantic_symbols(
    path: &RepoPath,
    language: Language,
    changed_ranges: &[(u32, u32)],
    symbols: &[String],
    facts: &RunFacts,
    violations: &mut Vec<(CodeRef, String)>,
) {
    for sem in facts
        .semantic
        .iter()
        .filter(|s| s.side == SourceSide::Head && s.language == language)
    {
        for sym in &sem.symbols {
            if &sym.definition.path == path
                && intersects(
                    sym.definition.start_line,
                    sym.definition.end_line,
                    changed_ranges,
                )
            {
                for ext in &sym.callees.external {
                    if symbol_matches(ext, symbols) {
                        violations.push((
                            sym.definition.clone(),
                            format!(
                                "forbidden symbol `{ext}` called in `{}` at {}:{}",
                                sym.name, path, sym.definition.start_line
                            ),
                        ));
                    }
                }
            }

            let sym_forms = semantic_symbol_forms(sym, language);
            if let Some(matched) = sym_forms.iter().find(|f| symbol_matches(f, symbols)) {
                for r in sym.callers.refs.iter().chain(&sym.references.refs) {
                    if &r.path == path && intersects(r.start_line, r.end_line, changed_ranges) {
                        violations.push((
                            r.clone(),
                            format!(
                                "forbidden symbol `{matched}` referenced at {}:{}",
                                r.path, r.start_line
                            ),
                        ));
                    }
                }
            }
        }
    }
}

fn check_file_scip_and_ast(
    path: &RepoPath,
    language: Language,
    symbols: &[String],
    check_facts: &RuleCheckFacts,
    reader: &dyn SnapshotReader,
    violations: &mut Vec<(CodeRef, String)>,
    gap_notes: &mut Vec<String>,
) -> bool {
    let mut unavailable = false;
    let path_str = path.as_str();
    let covered = covering_project(&check_facts.scip_projects, language, path_str);
    if let Some(project) = covered {
        for u in project
            .symbol_uses
            .iter()
            .filter(|u| &u.path == path && u.in_changed_construct)
        {
            if let Some(hit) = u.candidates.iter().find(|c| symbol_matches(c, symbols))
                && let Some(code_ref) = head_ref(reader, path, u.line, u.line)
            {
                violations.push((
                    code_ref,
                    format!("forbidden symbol `{hit}` referenced at {path}:{}", u.line),
                ));
            }
        }

        if project.status == BackendStatus::Ready {
            for (u_path, line, name) in &project.unresolved_calls {
                if u_path == path {
                    let note = format!("UNRESOLVED_CALL: {path}:{line} (`{name}`)");
                    if !gap_notes.contains(&note) {
                        gap_notes.push(note);
                    }
                }
            }
        }

        if let Some((code, note)) = scip_completeness_gap(project, path_str) {
            if code == "SCIP_INDEX_UNAVAILABLE" {
                unavailable = true;
            }

            if !gap_notes.contains(&note) {
                gap_notes.push(note);
            }
        }
    } else {
        unavailable = true;
        gap_notes.push(format!("{path_str}: no SCIP index for {language:?}"));
    }

    let scip_ready_project = covered.filter(|p| p.status == BackendStatus::Ready);
    if let Some(ast) = check_facts.ast_symbols.get(path) {
        if !ast.parsed {
            let err = ast.parse_error.as_deref().unwrap_or("file did not parse");
            gap_notes.push(format!("{path_str}: {err}"));
        }

        for u in ast.uses.iter().filter(|u| u.in_changed_construct) {
            if let Some(project) = scip_ready_project
                && let Some(col) = u.col
                && project
                    .local_positions
                    .contains(&(path.clone(), u.line, col))
            {
                continue;
            }

            if let Some(hit) = u.candidates.iter().find(|c| symbol_matches(c, symbols))
                && let Some(code_ref) = head_ref(reader, path, u.line, u.line)
            {
                violations.push((
                    code_ref,
                    format!("forbidden symbol `{hit}` referenced at {path}:{}", u.line),
                ));
            }
        }
    }

    unavailable
}

pub(super) fn eval_forbid_symbol(
    languages: &[String],
    symbols: &[String],
    scope: &Scope<'_>,
    facts: &RunFacts,
    check_facts: &RuleCheckFacts,
    reader: &dyn SnapshotReader,
) -> EvalOutcome {
    let mut violations = Vec::new();
    let mut gap_notes = Vec::new();
    let mut unavailable = false;
    let mut matched_files = 0usize;
    let mut inspected = Vec::new();

    for file in &scope.head_files {
        let Some(side) = file.side(SourceSide::Head) else {
            continue;
        };
        let path_str = side.path.as_str();
        if !languages.iter().any(|l| path_matches_language(path_str, l)) {
            continue;
        }

        matched_files += 1;
        if let Some(r) = head_ref(reader, &side.path, 1, 1) {
            inspected.push(r);
        }

        let Some((language, _)) = source_language(path_str) else {
            continue;
        };
        let changed_ranges = file.changed_lines(SourceSide::Head);
        unavailable |= check_file_scip_and_ast(
            &side.path,
            language,
            symbols,
            check_facts,
            reader,
            &mut violations,
            &mut gap_notes,
        );
        check_semantic_symbols(
            &side.path,
            language,
            &changed_ranges,
            symbols,
            facts,
            &mut violations,
        );
        for unseen in unseen_forbid_symbol_gaps(
            &side.path,
            &changed_ranges,
            check_facts.ast_symbols.get(&side.path),
            facts,
        ) {
            if !gap_notes.contains(&unseen) {
                gap_notes.push(unseen);
            }
        }
    }

    if !violations.is_empty() {
        return EvalOutcome::Violated {
            violations,
            limitations: gap_notes,
        };
    }

    if let Some((code, next, limits)) = scope.scope_gap() {
        return EvalOutcome::Unknown {
            reason_code: code,
            next_evidence_needed: next,
            limitations: limits,
        };
    }

    if matched_files == 0 {
        return EvalOutcome::NotApplicable {
            basis: format!("no changed files on HEAD match languages {languages:?}"),
        };
    }

    if !gap_notes.is_empty() {
        let code = if unavailable {
            "SCIP_INDEX_UNAVAILABLE"
        } else {
            "SCIP_INDEX_PARTIAL"
        };
        return EvalOutcome::Unknown {
            reason_code: code.into(),
            next_evidence_needed:
                "complete SCIP semantic index without unresolved references or unexpanded code"
                    .into(),
            limitations: gap_notes,
        };
    }

    EvalOutcome::Supported {
        inspected_refs: inspected,
    }
}
