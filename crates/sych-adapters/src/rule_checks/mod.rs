//! Adapter collection for deterministic `.sych/rules.yaml` `check:` matchers over pinned Git blobs.

mod ast_symbols;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use sych_core::config::{Rule, RuleCheck, SyntaxCheck};
use sych_core::rule_checks::{AstFileSymbols, RuleCheckFacts, ScipProject, SymbolUse};
use sych_core::{BackendStatus, Language, RepoPath, SourceSide, source_language};

use crate::architecture::Built;
use crate::git::LocalSnapshot;

fn intersects(start: u32, end: u32, ranges: &[(u32, u32)]) -> bool {
    ranges.iter().any(|&(s, e)| s <= end && start <= e)
}

/// Converts a built `HEAD` SCIP project model into [`ScipProject`], marking occurrences inside
/// changed constructs, changed imports or changed lines.
pub fn scip_project_from_built(
    snapshot: &LocalSnapshot,
    language: Language,
    project: String,
    built: Built,
    limitations: Vec<String>,
) -> ScipProject {
    let mut changed_by_path: BTreeMap<String, Vec<(u32, u32)>> = BTreeMap::new();
    for file in &snapshot.manifest.files {
        if let Some(side) = file.side(SourceSide::Head) {
            changed_by_path.insert(
                side.path.as_str().to_owned(),
                file.changed_lines(SourceSide::Head),
            );
        }
    }

    let mut symbol_uses = Vec::new();
    for occ in built.symbol_occurrences {
        let Some(changed_ranges) = changed_by_path.get(&occ.path) else {
            continue;
        };
        let Ok(repo_path) = occ.path.parse::<RepoPath>() else {
            continue;
        };
        let line_changed = intersects(occ.line, occ.line, changed_ranges);
        let in_changed_construct = if occ.in_import {
            line_changed
        } else if let Some((start, end)) = occ.enclosing_lines {
            intersects(start, end, changed_ranges)
        } else {
            line_changed
        };
        symbol_uses.push(SymbolUse {
            path: repo_path,
            line: occ.line,
            col: Some(occ.col),
            in_changed_construct,
            candidates: occ.candidates,
        });
    }

    let mut local_positions = BTreeSet::new();
    for (path, line, col) in built.local_positions {
        if changed_by_path.contains_key(&path)
            && let Ok(repo_path) = path.parse::<RepoPath>()
        {
            local_positions.insert((repo_path, line, col));
        }
    }

    let mut unresolved_calls = Vec::new();
    for unres in built.unresolved_uses {
        let Some(changed_ranges) = changed_by_path.get(&unres.path) else {
            continue;
        };
        let Ok(repo_path) = unres.path.parse::<RepoPath>() else {
            continue;
        };
        let in_changed = if let Some((start, end)) = unres.enclosing_lines {
            intersects(start, end, changed_ranges)
        } else {
            intersects(unres.line, unres.line, changed_ranges)
        };
        if in_changed {
            unresolved_calls.push((repo_path, unres.line, unres.name));
        }
    }

    ScipProject {
        language,
        project,
        status: BackendStatus::Ready,
        limitations,
        model: Some(built.model),
        indexed_paths: built.indexed_paths,
        unparsed: built.unparsed,
        unresolved: built.unresolved,
        unknowns: built.unknowns.into_iter().map(str::to_owned).collect(),
        symbol_uses,
        local_positions,
        unresolved_calls,
    }
}

/// Whether `rules` declares any `forbid_edge` or `forbid_symbol` matcher needing SCIP indexing.
pub fn needs_scip(rules: &[Rule]) -> bool {
    rules.iter().any(|r| {
        matches!(
            r.check,
            Some(RuleCheck::ForbidEdge { .. } | RuleCheck::ForbidSymbol { .. })
        )
    })
}

/// Collects [`RuleCheckFacts`] over pinned `HEAD` blobs for all active deterministic `RuleCheck`s.
pub fn collect(
    snapshot: &LocalSnapshot,
    rules: &[Rule],
    scip_projects: Vec<ScipProject>,
) -> RuleCheckFacts {
    let need_blank_line_if = rules.iter().any(|r| {
        matches!(
            r.check,
            Some(RuleCheck::Syntax {
                rule: SyntaxCheck::BlankLineAfterIf
            })
        )
    });
    let need_ast_symbols = rules
        .iter()
        .any(|r| matches!(r.check, Some(RuleCheck::ForbidSymbol { .. })));

    let mut blank_line_after_if = BTreeMap::new();
    let mut ast_symbols = BTreeMap::new();

    if need_blank_line_if || need_ast_symbols {
        for file in snapshot.manifest.files.iter().filter(|f| !f.hidden()) {
            let Some(side) = file.side(SourceSide::Head) else {
                continue;
            };
            let path = &side.path;
            let changed_ranges = file.changed_lines(SourceSide::Head);

            let is_rust = Path::new(path.as_str())
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"));
            if need_blank_line_if && is_rust {
                let check_res = match snapshot.blob(SourceSide::Head, path) {
                    Ok((_, text)) => match sych_style::check_source(&text) {
                        Ok(lines) => Ok(lines
                            .into_iter()
                            .filter_map(|l| u32::try_from(l).ok())
                            .collect()),
                        Err(err) => Err(format!("syn parse error: {err}")),
                    },
                    Err(err) => Err(format!("unreadable blob: {err}")),
                };
                blank_line_after_if.insert(path.clone(), check_res);
            }

            if need_ast_symbols && let Some((language, _)) = source_language(path.as_str()) {
                let extracted = match snapshot.blob(SourceSide::Head, path) {
                    Ok((_, text)) => ast_symbols::extract(language, path, &text, &changed_ranges),
                    Err(err) => AstFileSymbols {
                        parsed: false,
                        parse_error: Some(format!("unreadable blob: {err}")),
                        uses: Vec::new(),
                        construct_spans: Vec::new(),
                    },
                };
                ast_symbols.insert(path.clone(), extracted);
            }
        }
    }

    RuleCheckFacts {
        scip_projects,
        ast_symbols,
        blank_line_after_if,
    }
}
