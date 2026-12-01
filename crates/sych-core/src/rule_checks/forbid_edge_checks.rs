//! Deterministic `forbid_edge` evaluation and SCIP project completeness checks.

use crate::architecture::{file_matches_selectors, forbidden_edges, patterns_mention_test};
use crate::{
    BackendStatus, CodeRef, Language, RepoPath, RunFacts, SnapshotReader, SourceSide, SyntaxKind,
    source_language,
};

use super::{EvalOutcome, RuleCheckFacts, ScipProject, Scope, head_ref};

const UNSUPPORTED_EXTENSIONS: &[&str] = &[
    "java", "kt", "kts", "scala", "sc", "clj", "cljs", "cljc", "rb", "php", "cs", "swift", "c",
    "h", "cc", "cpp", "cxx", "hpp", "hh", "hxx", "ex", "exs", "gleam", "zig", "r", "R",
];

fn unsupported_code(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, ext)| UNSUPPORTED_EXTENSIONS.contains(&ext))
}

fn project_covers(project: &str, path: &str) -> bool {
    project.is_empty()
        || path == project
        || path
            .strip_prefix(project)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Picks the most specific `ScipProject` (longest `project` prefix) of `language` covering `path`.
pub(super) fn covering_project<'a>(
    projects: &'a [ScipProject],
    language: Language,
    path: &str,
) -> Option<&'a ScipProject> {
    projects
        .iter()
        .filter(|p| p.language == language && project_covers(&p.project, path))
        .max_by_key(|p| p.project.len())
}

pub(super) fn scip_completeness_gap(
    project: &ScipProject,
    path: &str,
) -> Option<(&'static str, String)> {
    if project.status != BackendStatus::Ready || project.model.is_none() {
        let detail = project
            .limitations
            .last()
            .cloned()
            .unwrap_or_else(|| format!("indexer status {:?}", project.status));
        return Some(("SCIP_INDEX_UNAVAILABLE", format!("{path}: {detail}")));
    }

    if !project.indexed_paths.contains(path) {
        return Some((
            "SCIP_INDEX_PARTIAL",
            format!("{path} is missing from the SCIP index"),
        ));
    }

    let mut reasons = Vec::new();
    if !project.unparsed.is_empty() {
        reasons.push(format!(
            "{} indexed files did not parse ({})",
            project.unparsed.len(),
            project
                .unparsed
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    if project.unresolved > 0 {
        reasons.push(format!(
            "{} member references in the project are unresolved by SCIP",
            project.unresolved
        ));
    }

    if !project.unknowns.is_empty() {
        reasons.push(project.unknowns.join(", "));
    }

    (!reasons.is_empty()).then(|| {
        (
            "SCIP_INDEX_PARTIAL",
            format!("{path}: {}", reasons.join("; ")),
        )
    })
}

pub(super) fn unseen_syntax_gaps(path: &RepoPath, facts: &RunFacts) -> Vec<String> {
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

fn collect_scope_edge_violations(
    from: &[String],
    to: &[String],
    scope: &Scope<'_>,
    check_facts: &RuleCheckFacts,
    reader: &dyn SnapshotReader,
) -> Vec<(CodeRef, String)> {
    let mut violations = Vec::new();
    for project in &check_facts.scip_projects {
        let Some(model) = &project.model else {
            continue;
        };
        if project.status != BackendStatus::Ready {
            continue;
        }

        for edge in forbidden_edges(model, from, to) {
            let Ok(edge_path) = edge.path.parse::<RepoPath>() else {
                continue;
            };
            let scope_involved = edge
                .involved_paths
                .iter()
                .filter_map(|p| p.parse::<RepoPath>().ok())
                .find(|p| scope.contains_edge_path(p));
            if !scope.contains_edge_path(&edge_path) && scope_involved.is_none() {
                continue;
            }

            let anchor = head_ref(reader, &edge_path, edge.line, edge.line).or_else(|| {
                scope_involved
                    .as_ref()
                    .and_then(|p| head_ref(reader, p, 1, 1))
            });
            if let Some(code_ref) = anchor {
                violations.push((
                    code_ref,
                    format!(
                        "`{}` references `{}` (`{}`) at {}:{}",
                        edge.from_module, edge.to_module, edge.item, edge.path, edge.line
                    ),
                ));
            }
        }
    }
    violations
}

#[derive(Default)]
struct EdgeGapState {
    partial_notes: Vec<String>,
    inspected: Vec<CodeRef>,
    source_files: usize,
    unavailable: bool,
}

impl EdgeGapState {
    fn push_note(&mut self, note: String) {
        if !self.partial_notes.contains(&note) {
            self.partial_notes.push(note);
        }
    }

    fn inspect_path(
        &mut self,
        path: &RepoPath,
        is_linked: bool,
        any_ready_project: bool,
        facts: &RunFacts,
        check_facts: &RuleCheckFacts,
        reader: &dyn SnapshotReader,
    ) {
        let path_str = path.as_str();
        if let Some((language, _)) = source_language(path_str) {
            self.source_files += 1;
            if let Some(r) = head_ref(reader, path, 1, 1)
                && !self.inspected.contains(&r)
            {
                self.inspected.push(r);
            }

            match covering_project(&check_facts.scip_projects, language, path_str) {
                None => {
                    if is_linked && any_ready_project {
                        self.push_note(format!(
                            "{path_str}: linked project is missing from the SCIP index"
                        ));
                    } else {
                        self.unavailable = true;
                        self.push_note(format!("{path_str}: no SCIP index for {language:?}"));
                    }
                }
                Some(project) => {
                    if let Some((code, note)) = scip_completeness_gap(project, path_str) {
                        if code == "SCIP_INDEX_UNAVAILABLE" {
                            self.unavailable = true;
                        }

                        self.push_note(note);
                    }
                }
            }

            for unseen in unseen_syntax_gaps(path, facts) {
                self.push_note(unseen);
            }
        } else if unsupported_code(path_str) {
            self.unavailable = true;
            self.push_note(format!(
                "{path_str}: language has no SCIP dependency indexer"
            ));
        }
    }

    fn check_unindexed_project_files(
        &mut self,
        from: &[String],
        to: &[String],
        scope_paths: &[&RepoPath],
        check_facts: &RuleCheckFacts,
    ) {
        let check_tests = patterns_mention_test(from) || patterns_mention_test(to);

        for project in &check_facts.scip_projects {
            if project.status != BackendStatus::Ready {
                continue;
            }

            let Some(model) = &project.model else {
                continue;
            };
            let covers_scope = scope_paths.iter().any(|p| {
                source_language(p.as_str()).is_some_and(|(l, _)| l == project.language)
                    && covering_project(&check_facts.scip_projects, project.language, p.as_str())
                        .is_some_and(|cp| cp.project == project.project)
            });

            let missing: Vec<&str> = model
                .files
                .iter()
                .filter(|f| !project.indexed_paths.contains(&f.path))
                .filter(|f| {
                    let matches = file_matches_selectors(&model.tree, f, from, to, covers_scope);
                    if covers_scope {
                        !f.test || (check_tests && matches)
                    } else {
                        (!f.test || check_tests) && matches
                    }
                })
                .map(|f| f.path.as_str())
                .collect();

            if !missing.is_empty() {
                self.push_note(format!(
                    "{} project source files are missing from the SCIP index ({})",
                    missing.len(),
                    missing
                        .iter()
                        .take(3)
                        .copied()
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
    }
}

pub(super) fn eval_forbid_edge(
    from: &[String],
    to: &[String],
    scope: &Scope<'_>,
    facts: &RunFacts,
    check_facts: &RuleCheckFacts,
    reader: &dyn SnapshotReader,
) -> EvalOutcome {
    let violations = collect_scope_edge_violations(from, to, scope, check_facts, reader);
    let mut state = EdgeGapState::default();
    let any_ready_project = check_facts
        .scip_projects
        .iter()
        .any(|p| p.status == BackendStatus::Ready && p.model.is_some());

    let mut head_paths: Vec<&RepoPath> = Vec::new();
    for file in &scope.head_files {
        let Some(side) = file.side(SourceSide::Head) else {
            continue;
        };
        head_paths.push(&side.path);
        state.inspect_path(
            &side.path,
            false,
            any_ready_project,
            facts,
            check_facts,
            reader,
        );
    }

    let mut all_checked_paths = head_paths.clone();
    for linked_path in &scope.linked_paths {
        if head_paths.contains(&linked_path) || head_ref(reader, linked_path, 1, 1).is_none() {
            continue;
        }

        all_checked_paths.push(linked_path);
        state.inspect_path(
            linked_path,
            true,
            any_ready_project,
            facts,
            check_facts,
            reader,
        );
    }

    state.check_unindexed_project_files(from, to, &all_checked_paths, check_facts);

    if !violations.is_empty() {
        return EvalOutcome::Violated {
            violations,
            limitations: state.partial_notes,
        };
    }

    if let Some((code, next, limits)) = scope.scope_gap() {
        return EvalOutcome::Unknown {
            reason_code: code,
            next_evidence_needed: next,
            limitations: limits,
        };
    }

    if !state.partial_notes.is_empty() {
        let code = if state.unavailable {
            "SCIP_INDEX_UNAVAILABLE"
        } else {
            "SCIP_INDEX_PARTIAL"
        };
        return EvalOutcome::Unknown {
            reason_code: code.into(),
            next_evidence_needed:
                "complete SCIP index without unresolved symbols or unexpanded code for every touched project"
                    .into(),
            limitations: state.partial_notes,
        };
    }

    if state.source_files == 0 {
        return EvalOutcome::NotApplicable {
            basis: "no source files on HEAD in the matched scope".into(),
        };
    }

    EvalOutcome::Supported {
        inspected_refs: state.inspected,
    }
}
