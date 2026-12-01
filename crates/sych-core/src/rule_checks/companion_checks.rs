//! Companion effect checks (`EffectCheck::RequireCompanion`) over `EffectLedger` and `SyntaxFacts`.

use std::collections::{BTreeMap, BTreeSet};

use crate::broker::UNRESOLVED_IMPORT;
use crate::config::EffectKind;
use crate::effects::{LEDGER_GAPS, Resolution, effect_of, language_str};
use crate::{CodeRef, RepoPath, RunFacts, SnapshotReader, SourceSide, SyntaxKind, source_language};

use super::effect_checks::{
    collect_inspected, entry_in_scope, registry_changed_gaps, syntax_and_file_gaps,
};
use super::effect_shapes::{
    EFFECT_LEDGER_INCOMPLETE, EffectMode, is_pattern_extracted, matches_companion_patterns,
};
use super::{EvalOutcome, Scope};

#[derive(Clone)]
struct HeadEffect {
    kind: EffectKind,
    target: String,
    registry_id: Option<String>,
    code_ref: CodeRef,
    dynamic_unknown: bool,
    is_tx_boundary: bool,
}

#[derive(Clone, Copy)]
struct CompanionFlags<'a> {
    has_dynamic_construct: bool,
    has_unresolved_import: bool,
    companion_unextracted: bool,
    incomplete_syntax: Option<&'a str>,
}

type ConstructKey = (RepoPath, Option<String>);

fn file_syntax_incomplete(path: &RepoPath, facts: &RunFacts) -> Option<String> {
    let path_str = path.as_str();
    let Some((lang, _)) = source_language(path_str) else {
        return Some(format!(
            "{path_str}: language has no effect syntax extractor"
        ));
    };
    let Some(doc) = facts
        .syntax
        .iter()
        .find(|d| d.side == SourceSide::Head && d.language == lang)
    else {
        return Some(format!("{path_str}: syntax facts did not run for {lang:?}"));
    };
    match doc.files.get(path_str) {
        None => return Some(format!("{path_str}: file is missing from syntax facts")),
        Some(status) if status != "ok" => return Some(format!("{path_str}: {status}")),
        Some(_) => {}
    }

    doc.limitations
        .iter()
        .find(|lim| {
            lim.strip_prefix(path_str)
                .is_some_and(|rest| rest.starts_with(':'))
        })
        .cloned()
}

fn collect_head_effects(
    scope: &Scope<'_>,
    facts: &RunFacts,
    inspected: &mut Vec<CodeRef>,
) -> (
    BTreeMap<ConstructKey, Vec<HeadEffect>>,
    BTreeSet<ConstructKey>,
    BTreeSet<RepoPath>,
) {
    let mut by_construct: BTreeMap<ConstructKey, Vec<HeadEffect>> = BTreeMap::new();
    let mut dynamic_constructs: BTreeSet<ConstructKey> = BTreeSet::new();
    let mut unresolved_import_files: BTreeSet<RepoPath> = BTreeSet::new();

    for entry in facts
        .ledger
        .entries
        .iter()
        .filter(|e| !e.head.is_empty() && entry_in_scope(e, scope))
    {
        let key = (entry.path.clone(), entry.symbol.clone());
        if entry.resolution == Resolution::DynamicUnknown {
            dynamic_constructs.insert(key.clone());
        }

        let Some(first) = entry.head.first() else {
            continue;
        };
        inspected.push(first.code_ref.clone());
        by_construct.entry(key).or_default().push(HeadEffect {
            kind: entry.kind,
            target: entry.target.clone(),
            registry_id: entry.registry_id.clone(),
            code_ref: first.code_ref.clone(),
            dynamic_unknown: entry.resolution == Resolution::DynamicUnknown,
            is_tx_boundary: entry.shape == SyntaxKind::TxBoundary,
        });
    }

    // Include `SyntaxFacts` on HEAD so unchanged `Preserved` companion/trigger effects pruned
    // from `EffectLedger` remain visible in the same `(path, symbol)`.
    for doc in facts.syntax.iter().filter(|d| d.side == SourceSide::Head) {
        for fact in doc
            .facts
            .iter()
            .filter(|f| scope.unit_paths.contains(&f.code_ref.path))
        {
            let key = (fact.code_ref.path.clone(), fact.symbol.clone());
            if fact.kind == SyntaxKind::Import && fact.subject.as_deref() == Some(UNRESOLVED_IMPORT)
            {
                unresolved_import_files.insert(fact.code_ref.path.clone());
                if fact.symbol.is_some() {
                    dynamic_constructs.insert(key);
                }

                continue;
            }

            if matches!(
                fact.kind,
                SyntaxKind::DynamicDispatch
                    | SyntaxKind::MonkeyPatch
                    | SyntaxKind::RuntimeRegistration
                    | SyntaxKind::InterfaceCall
                    | SyntaxKind::UnexpandedMacro
                    | SyntaxKind::InactiveCfg
            ) {
                dynamic_constructs.insert(key);
                continue;
            }

            let Some((kind, target)) = effect_of(fact, doc.language, &facts.ledger.registry) else {
                continue;
            };
            let lang_name = language_str(doc.language);
            let registry_id = (fact.kind == SyntaxKind::RegisteredEffectCall)
                .then(|| {
                    facts
                        .ledger
                        .registry
                        .iter()
                        .find(|b| {
                            b.symbol == target
                                && b.language.as_deref().is_none_or(|l| l == lang_name)
                        })
                        .map(|b| b.registry_id.clone())
                })
                .flatten();
            let is_tx_boundary = fact.kind == SyntaxKind::TxBoundary;
            let list = by_construct.entry(key).or_default();
            if !list
                .iter()
                .any(|e| e.kind == kind && e.target == target && e.is_tx_boundary == is_tx_boundary)
            {
                list.push(HeadEffect {
                    kind,
                    target,
                    registry_id,
                    code_ref: fact.code_ref.clone(),
                    dynamic_unknown: false,
                    is_tx_boundary,
                });
            }
        }
    }

    (by_construct, dynamic_constructs, unresolved_import_files)
}

fn check_construct_companion(
    key: &ConstructKey,
    effects_in_sym: &[HeadEffect],
    flags: CompanionFlags<'_>,
    selectors: (&[String], &[String]),
    violations: &mut Vec<(CodeRef, String)>,
    unknown_notes: &mut Vec<String>,
) -> Option<&'static str> {
    let (trigger_effects, required_effects) = selectors;
    let triggers: Vec<&HeadEffect> = effects_in_sym
        .iter()
        .filter(|e| {
            matches_companion_patterns(
                e.kind,
                &e.target,
                e.registry_id.as_deref(),
                e.is_tx_boundary,
                trigger_effects,
            )
        })
        .collect();
    if triggers.is_empty() {
        return None;
    }

    let (path, symbol) = key;
    if let Some(reason) = flags.incomplete_syntax {
        unknown_notes.push(format!(
            "{}: `{path}` has incomplete HEAD syntax facts ({reason})",
            LEDGER_GAPS[0]
        ));
        return Some(LEDGER_GAPS[0]);
    }

    let has_dynamic =
        flags.has_dynamic_construct || effects_in_sym.iter().any(|e| e.dynamic_unknown);
    let Some(sym_name) = symbol.as_deref() else {
        unknown_notes.push(format!(
            "{}: trigger effect `{}` at {}:{} has no resolved enclosing symbol",
            LEDGER_GAPS[0], triggers[0].target, path, triggers[0].code_ref.start_line
        ));
        return Some(LEDGER_GAPS[0]);
    };

    let has_companion = effects_in_sym.iter().any(|e| {
        matches_companion_patterns(
            e.kind,
            &e.target,
            e.registry_id.as_deref(),
            e.is_tx_boundary,
            required_effects,
        )
    });

    if has_companion {
        if has_dynamic {
            unknown_notes.push(format!(
                "{}: `{path}#{sym_name}` contains unresolved dynamic calls",
                LEDGER_GAPS[0]
            ));
            return Some(LEDGER_GAPS[0]);
        }

        return None;
    }

    if has_dynamic {
        unknown_notes.push(format!(
            "{}: `{path}#{sym_name}` has trigger `{}` without static companion {:?}, \
             but contains `DynamicUnknown` / dynamic calls",
            LEDGER_GAPS[0], triggers[0].target, required_effects
        ));
        return Some(LEDGER_GAPS[0]);
    }

    if flags.has_unresolved_import {
        unknown_notes.push(format!(
            "{}: `{path}#{sym_name}` has trigger `{}` without static companion {:?}, \
             but `{path}` has unresolved imports",
            LEDGER_GAPS[0], triggers[0].target, required_effects
        ));
        return Some(LEDGER_GAPS[0]);
    }

    if flags.companion_unextracted {
        unknown_notes.push(format!(
            "{EFFECT_LEDGER_INCOMPLETE}: `{path}#{sym_name}` required companion {required_effects:?} cannot be statically extracted in this language"
        ));
        return Some(EFFECT_LEDGER_INCOMPLETE);
    }

    for trig in triggers {
        violations.push((
            trig.code_ref.clone(),
            format!(
                "effect `{}` in `{path}#{sym_name}` is missing required companion effect {:?} on HEAD",
                trig.target, required_effects
            ),
        ));
    }
    None
}

pub(super) fn eval_require_companion(
    trigger_effects: &[String],
    required_effects: &[String],
    scope: &Scope<'_>,
    facts: &RunFacts,
    reader: &dyn SnapshotReader,
) -> EvalOutcome {
    let mut violations = Vec::new();
    let mut unknown_notes = Vec::new();
    let mut unknown_code: Option<String> = None;
    let mut inspected = Vec::new();

    let all_patterns: Vec<String> = trigger_effects
        .iter()
        .chain(required_effects)
        .cloned()
        .collect();
    for reg_gap in registry_changed_gaps(facts, scope, &all_patterns, &[]) {
        unknown_code.get_or_insert_with(|| LEDGER_GAPS[1].into());
        unknown_notes.push(reg_gap);
    }

    let (by_construct, dynamic_constructs, unresolved_import_files) =
        collect_head_effects(scope, facts, &mut inspected);

    for (key, effects_in_sym) in &by_construct {
        let incomplete_reason = file_syntax_incomplete(&key.0, facts);
        let companion_unextracted = source_language(key.0.as_str()).is_none_or(|(lang, _)| {
            !required_effects
                .iter()
                .all(|p| is_pattern_extracted(lang, p, &facts.ledger.registry))
        });
        let flags = CompanionFlags {
            has_dynamic_construct: dynamic_constructs.contains(key),
            has_unresolved_import: unresolved_import_files.contains(&key.0),
            companion_unextracted,
            incomplete_syntax: incomplete_reason.as_deref(),
        };
        if let Some(code) = check_construct_companion(
            key,
            effects_in_sym,
            flags,
            (trigger_effects, required_effects),
            &mut violations,
            &mut unknown_notes,
        ) {
            unknown_code.get_or_insert_with(|| code.into());
        }
    }

    let mode = EffectMode::RequireCompanion {
        trigger_effects,
        required_effects,
    };
    for (code, note) in syntax_and_file_gaps(scope, facts, mode, &mut inspected) {
        unknown_code.get_or_insert(code);
        if !unknown_notes.contains(&note) {
            unknown_notes.push(note);
        }
    }

    if !violations.is_empty() {
        return EvalOutcome::Violated {
            violations,
            limitations: unknown_notes,
        };
    }

    if let Some((code, next, limits)) = scope.scope_gap() {
        return EvalOutcome::Unknown {
            reason_code: code,
            next_evidence_needed: next,
            limitations: limits,
        };
    }

    if let Some(code) = unknown_code {
        return EvalOutcome::Unknown {
            reason_code: code,
            next_evidence_needed:
                "resolved enclosing symbols without DynamicUnknown or changed registry implementations"
                    .into(),
            limitations: unknown_notes,
        };
    }

    collect_inspected(scope, reader, &mut inspected);
    EvalOutcome::Supported {
        inspected_refs: inspected,
    }
}
