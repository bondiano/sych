//! Deterministic `effect` checks over [`EffectLedger`] and [`SyntaxFacts`].

use std::collections::BTreeSet;

use crate::broker::UNRESOLVED_IMPORT;
use crate::config::{EffectCheck, EffectKind};
use crate::effects::{
    BindingStatus, LEDGER_GAPS, LedgerEntry, RegistryBinding, Resolution, effect_of, language_str,
    lifetime, transaction,
};
use crate::{
    CodeRef, Language, RepoPath, RunFacts, SnapshotReader, SourceSide, SyntaxFact, SyntaxKind,
    source_language,
};

use super::companion_checks::eval_require_companion;
use super::effect_shapes::{
    EFFECT_LEDGER_INCOMPLETE, EffectMode, language_effect_gap, matches_selector,
};
use super::{EvalOutcome, Scope, head_ref};

const UNSUPPORTED_EXTENSIONS: &[&str] = &[
    "java", "kt", "kts", "scala", "sc", "clj", "cljs", "cljc", "rb", "php", "cs", "swift", "c",
    "h", "cc", "cpp", "cxx", "hpp", "hh", "hxx", "ex", "exs", "gleam", "zig", "r", "R",
];

pub(super) fn entry_in_scope(entry: &LedgerEntry, scope: &Scope<'_>) -> bool {
    scope.unit_paths.contains(&entry.path)
        || entry
            .head
            .iter()
            .any(|o| scope.unit_paths.contains(&o.code_ref.path))
}

fn fact_effect_gap(path_str: &str, f: &SyntaxFact) -> Option<(String, String)> {
    match f.kind {
        SyntaxKind::DynamicDispatch
        | SyntaxKind::MonkeyPatch
        | SyntaxKind::RuntimeRegistration
        | SyntaxKind::InterfaceCall => Some((
            LEDGER_GAPS[0].into(),
            format!(
                "{path_str}:{}: dynamic or interface construct `{}` may hide effects",
                f.code_ref.start_line, f.detail
            ),
        )),
        SyntaxKind::UnexpandedMacro | SyntaxKind::InactiveCfg => Some((
            LEDGER_GAPS[0].into(),
            format!(
                "{path_str}:{}: uninspected `{:?}` (`{}`)",
                f.code_ref.start_line, f.kind, f.detail
            ),
        )),
        SyntaxKind::Import if f.subject.as_deref() == Some(UNRESOLVED_IMPORT) => Some((
            LEDGER_GAPS[0].into(),
            format!(
                "{path_str}:{}: unresolved import `{}` may hide effects",
                f.code_ref.start_line, f.detail
            ),
        )),
        _ => None,
    }
}

pub(super) fn syntax_and_file_gaps(
    scope: &Scope<'_>,
    facts: &RunFacts,
    mode: EffectMode<'_>,
    inspected: &mut Vec<CodeRef>,
) -> Vec<(String, String)> {
    let mut gaps = Vec::new();
    for file in &scope.head_files {
        let Some(side) = file.side(SourceSide::Head) else {
            continue;
        };
        let path_str = side.path.as_str();
        if let Some((lang, _)) = source_language(path_str) {
            if let Some(r) = head_ref_from_facts(facts, &side.path) {
                inspected.push(r);
            }

            if let Some(gap) = language_effect_gap(path_str, lang, mode, &facts.ledger.registry) {
                gaps.push(gap);
            }

            let doc = facts
                .syntax
                .iter()
                .find(|d| d.side == SourceSide::Head && d.language == lang);
            let Some(doc) = doc else {
                gaps.push((
                    LEDGER_GAPS[0].into(),
                    format!("{path_str}: syntax facts did not run for {lang:?}"),
                ));
                continue;
            };
            match doc.files.get(path_str) {
                None => gaps.push((
                    LEDGER_GAPS[0].into(),
                    format!("{path_str}: file is missing from syntax facts"),
                )),
                Some(status) if status != "ok" => gaps.push((
                    "SYNTAX_PARSE_FAILED".into(),
                    format!("{path_str}: {status}"),
                )),
                Some(_) => {}
            }

            for lim in &doc.limitations {
                if lim
                    .strip_prefix(path_str)
                    .is_some_and(|rest| rest.starts_with(':'))
                {
                    gaps.push((LEDGER_GAPS[0].into(), lim.clone()));
                }
            }

            for f in doc.facts.iter().filter(|f| f.code_ref.path == side.path) {
                if let Some(gap) = fact_effect_gap(path_str, f) {
                    gaps.push(gap);
                }
            }
        } else if path_str
            .rsplit_once('.')
            .is_some_and(|(_, ext)| UNSUPPORTED_EXTENSIONS.contains(&ext))
        {
            gaps.push((
                EFFECT_LEDGER_INCOMPLETE.into(),
                format!("{path_str}: language has no effect ledger extractor"),
            ));
        }
    }
    gaps
}

fn head_ref_from_facts(facts: &RunFacts, path: &RepoPath) -> Option<CodeRef> {
    facts
        .ledger
        .entries
        .iter()
        .flat_map(|e| &e.head)
        .find(|o| &o.code_ref.path == path)
        .map(|o| o.code_ref.clone())
        .or_else(|| {
            facts
                .syntax
                .iter()
                .filter(|d| d.side == SourceSide::Head)
                .flat_map(|d| &d.facts)
                .find(|f| &f.code_ref.path == path)
                .map(|f| f.code_ref.clone())
        })
}

pub(super) fn registry_changed_gaps(
    facts: &RunFacts,
    scope: &Scope<'_>,
    effects: &[String],
    kinds: &[EffectKind],
) -> Vec<String> {
    facts
        .ledger
        .registry
        .iter()
        .filter(|b| b.status == BindingStatus::ImplementationChanged)
        .filter(|b| {
            matches_selector(
                b.kind,
                &b.symbol,
                Some(b.registry_id.as_str()),
                effects,
                kinds,
            ) && (b
                .implementation
                .iter()
                .any(|i| scope.unit_paths.contains(&i.path))
                || facts.ledger.entries.iter().any(|e| {
                    entry_in_scope(e, scope)
                        && e.registry_id.as_deref() == Some(b.registry_id.as_str())
                })
                || facts
                    .syntax
                    .iter()
                    .filter(|d| {
                        d.side == SourceSide::Head
                            && b.language
                                .as_deref()
                                .is_none_or(|l| l == language_str(d.language))
                    })
                    .flat_map(|d| &d.facts)
                    .any(|f| {
                        f.kind == SyntaxKind::RegisteredEffectCall
                            && f.detail == b.symbol
                            && scope.unit_paths.contains(&f.code_ref.path)
                    }))
        })
        .map(|b| {
            format!(
                "{}: registry `{}` ({}) implementation changed in this diff",
                LEDGER_GAPS[1], b.registry_id, b.symbol
            )
        })
        .collect()
}

pub(super) fn collect_inspected(
    scope: &Scope<'_>,
    reader: &dyn SnapshotReader,
    existing: &mut Vec<CodeRef>,
) {
    if !existing.is_empty() {
        return;
    }

    for file in &scope.head_files {
        if let Some(side) = file.side(SourceSide::Head)
            && let Some(r) = head_ref(reader, &side.path, 1, 1)
        {
            existing.push(r);
        }
    }
}

struct HeadOcc {
    kind: EffectKind,
    target: String,
    shape: SyntaxKind,
    language: Language,
    registry_id: Option<String>,
    effect_id: String,
    code_ref: CodeRef,
    transaction_scope: String,
    lifetime_scope: String,
    resolution: Resolution,
}

type SeenKey = (RepoPath, u32, u32, String);

fn seen_key(code_ref: &CodeRef, kind: EffectKind, target: &str) -> SeenKey {
    (
        code_ref.path.clone(),
        code_ref.start_line,
        code_ref.end_line,
        format!("{kind:?}:{target}"),
    )
}

fn collect_scope_head_occs(scope: &Scope<'_>, facts: &RunFacts) -> Vec<HeadOcc> {
    let mut occs = Vec::new();
    let mut seen: BTreeSet<SeenKey> = BTreeSet::new();

    for entry in facts
        .ledger
        .entries
        .iter()
        .filter(|e| !e.head.is_empty() && entry_in_scope(e, scope))
    {
        for occ in &entry.head {
            seen.insert(seen_key(&occ.code_ref, entry.kind, &entry.target));
            occs.push(HeadOcc {
                kind: entry.kind,
                target: entry.target.clone(),
                shape: entry.shape,
                language: entry.language,
                registry_id: entry.registry_id.clone(),
                effect_id: entry.effect_id.clone(),
                code_ref: occ.code_ref.clone(),
                transaction_scope: occ.transaction_scope.clone(),
                lifetime_scope: occ.lifetime_scope.clone(),
                resolution: entry.resolution,
            });
        }
    }

    for doc in facts.syntax.iter().filter(|d| d.side == SourceSide::Head) {
        let lang_name = language_str(doc.language);
        for fact in doc
            .facts
            .iter()
            .filter(|f| scope.unit_paths.contains(&f.code_ref.path))
        {
            let Some((kind, target)) = effect_of(fact, doc.language, &facts.ledger.registry) else {
                continue;
            };
            if !seen.insert(seen_key(&fact.code_ref, kind, &target)) {
                continue;
            }

            let binding = (fact.kind == SyntaxKind::RegisteredEffectCall)
                .then(|| {
                    facts.ledger.registry.iter().find(|b| {
                        b.symbol == target && b.language.as_deref().is_none_or(|l| l == lang_name)
                    })
                })
                .flatten();
            let tx_scope = transaction(fact, &doc.facts, doc.language);
            let life_scope = lifetime(fact, &doc.facts);
            let dynamic = doc.facts.iter().any(|f| {
                f.symbol == fact.symbol
                    && f.code_ref.path == fact.code_ref.path
                    && matches!(
                        f.kind,
                        SyntaxKind::DynamicDispatch | SyntaxKind::MonkeyPatch
                    )
            });
            let resolution = if dynamic || tx_scope.starts_with("unknown (receiver") {
                Resolution::DynamicUnknown
            } else if doc.language == Language::Python
                || binding.is_some_and(|b| !b.carries_guarantees())
            {
                Resolution::Partial
            } else {
                Resolution::Resolved
            };
            occs.push(HeadOcc {
                kind,
                effect_id: format!(
                    "{kind:?}:{target}@{}#{}",
                    fact.code_ref.path,
                    fact.symbol.as_deref().unwrap_or("<module>")
                ),
                target,
                shape: fact.kind,
                language: doc.language,
                registry_id: binding.map(|b| b.registry_id.clone()),
                code_ref: fact.code_ref.clone(),
                transaction_scope: tx_scope,
                lifetime_scope: life_scope,
                resolution,
            });
        }
    }

    occs
}

fn tx_occ_unresolved(occ: &HeadOcc, registry: &[RegistryBinding]) -> bool {
    occ.resolution == Resolution::DynamicUnknown
        || (occ.resolution != Resolution::Resolved && occ.language != Language::Go)
        || occ.registry_id.as_deref().is_some_and(|id| {
            registry
                .iter()
                .any(|b| b.registry_id == id && !b.carries_guarantees())
        })
}

fn eval_require_transaction(
    effects: &[String],
    kinds: &[EffectKind],
    scope: &Scope<'_>,
    facts: &RunFacts,
    reader: &dyn SnapshotReader,
) -> EvalOutcome {
    let mut violations = Vec::new();
    let mut unknown_notes = Vec::new();
    let mut unknown_code: Option<String> = None;
    let mut inspected = Vec::new();

    for reg_gap in registry_changed_gaps(facts, scope, effects, kinds) {
        unknown_code.get_or_insert_with(|| LEDGER_GAPS[1].into());
        unknown_notes.push(reg_gap);
    }

    for occ in collect_scope_head_occs(scope, facts)
        .into_iter()
        .filter(|o| o.shape != SyntaxKind::TxBoundary)
        .filter(|o| matches_selector(o.kind, &o.target, o.registry_id.as_deref(), effects, kinds))
    {
        if occ.registry_id.as_deref().is_some_and(|id| {
            facts
                .ledger
                .registry
                .iter()
                .any(|b| b.registry_id == id && b.status == BindingStatus::ImplementationChanged)
        }) {
            unknown_code.get_or_insert_with(|| LEDGER_GAPS[1].into());
            let msg = format!(
                "{}: `{}` registry implementation changed",
                LEDGER_GAPS[1], occ.effect_id
            );
            if !unknown_notes.contains(&msg) {
                unknown_notes.push(msg);
            }
        }

        inspected.push(occ.code_ref.clone());
        if occ.transaction_scope.starts_with("none") {
            violations.push((
                occ.code_ref.clone(),
                format!(
                    "effect `{}` runs outside a transaction (`{}`) at {}:{}",
                    occ.target, occ.transaction_scope, occ.code_ref.path, occ.code_ref.start_line
                ),
            ));
        } else if !occ.transaction_scope.starts_with("transaction") {
            unknown_code.get_or_insert_with(|| LEDGER_GAPS[0].into());
            unknown_notes.push(format!(
                "{}: `{}` transaction scope is `{}` at {}:{}",
                LEDGER_GAPS[0],
                occ.target,
                occ.transaction_scope,
                occ.code_ref.path,
                occ.code_ref.start_line
            ));
        } else if tx_occ_unresolved(&occ, &facts.ledger.registry) {
            unknown_code.get_or_insert_with(|| LEDGER_GAPS[0].into());
            unknown_notes.push(format!(
                "{}: `{}` resolution is {:?}, not Resolved",
                LEDGER_GAPS[0], occ.effect_id, occ.resolution
            ));
        }
    }

    let mode = EffectMode::RequireTransaction { effects, kinds };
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
                "resolved transaction receiver and current registry bindings for every matched effect"
                    .into(),
            limitations: unknown_notes,
        };
    }

    collect_inspected(scope, reader, &mut inspected);
    EvalOutcome::Supported {
        inspected_refs: inspected,
    }
}

fn eval_forbid_detached(
    effects: &[String],
    kinds: &[EffectKind],
    scope: &Scope<'_>,
    facts: &RunFacts,
    reader: &dyn SnapshotReader,
) -> EvalOutcome {
    let mut violations = Vec::new();
    let mut unknown_notes = Vec::new();
    let mut unknown_code: Option<String> = None;
    let mut inspected = Vec::new();

    for reg_gap in registry_changed_gaps(facts, scope, effects, kinds) {
        unknown_code.get_or_insert_with(|| LEDGER_GAPS[1].into());
        unknown_notes.push(reg_gap);
    }

    for occ in collect_scope_head_occs(scope, facts)
        .into_iter()
        .filter(|o| matches_selector(o.kind, &o.target, o.registry_id.as_deref(), effects, kinds))
    {
        inspected.push(occ.code_ref.clone());
        if occ.lifetime_scope.starts_with("detached:") {
            violations.push((
                occ.code_ref.clone(),
                format!(
                    "effect `{}` runs in `{}` lifetime scope at {}:{}",
                    occ.target, occ.lifetime_scope, occ.code_ref.path, occ.code_ref.start_line
                ),
            ));
        }

        if occ.resolution == Resolution::DynamicUnknown {
            unknown_code.get_or_insert_with(|| LEDGER_GAPS[0].into());
            let note = format!(
                "{}: `{}` has DynamicUnknown resolution",
                LEDGER_GAPS[0], occ.effect_id
            );
            if !unknown_notes.contains(&note) {
                unknown_notes.push(note);
            }
        }
    }

    let mode = EffectMode::ForbidDetached { effects, kinds };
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
                "statically resolved lifetime scopes and current registry bindings for matched effects"
                    .into(),
            limitations: unknown_notes,
        };
    }

    collect_inspected(scope, reader, &mut inspected);
    EvalOutcome::Supported {
        inspected_refs: inspected,
    }
}

pub(super) fn eval_effect(
    rule: &EffectCheck,
    scope: &Scope<'_>,
    facts: &RunFacts,
    reader: &dyn SnapshotReader,
) -> EvalOutcome {
    match rule {
        EffectCheck::RequireTransaction { effects, kinds } => {
            eval_require_transaction(effects, kinds, scope, facts, reader)
        }
        EffectCheck::ForbidDetached { effects, kinds } => {
            eval_forbid_detached(effects, kinds, scope, facts, reader)
        }
        EffectCheck::RequireCompanion {
            trigger_effects,
            required_effects,
        } => eval_require_companion(trigger_effects, required_effects, scope, facts, reader),
    }
}
