//! Evidence and deterministic `Finding` construction for `RuleCheck` matchers.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::config::{RuleCheck, RuleSeverity, SyntaxCheck};
use crate::{
    BindingKind, CodeRef, Completeness, Evidence, EvidenceBinding, EvidenceId, EvidenceKind,
    Finding, FindingCategory, FindingId, Lifecycle, PlannedPreference, Producer, RepoPath,
    ReviewLanguage, SchemaVersion, Severity, SourceSnapshot, Support, Timestamp, TrustClass,
    Validity, canonical_sha256, derived_uuid, sha256,
};

#[derive(Serialize)]
struct CheckArtifact<'a> {
    rule_id: &'a str,
    rule_version: u32,
    status: &'a str,
    code_refs: &'a [CodeRef],
    conditions: &'a [String],
    limitations: &'a [String],
}

pub(super) struct EvidenceSpec<'a> {
    pub rule_id: &'a str,
    pub rule_version: u32,
    pub kind: EvidenceKind,
    pub completeness: Completeness,
    pub status_label: &'a str,
    pub code_refs: Vec<CodeRef>,
    pub conditions: Vec<String>,
    pub limitations: Vec<String>,
}

pub(super) fn make_evidence(
    snapshot: &SourceSnapshot,
    spec: EvidenceSpec<'_>,
    now: Timestamp,
) -> Option<Evidence> {
    let version = spec.rule_version.to_string();
    let id = EvidenceId(derived_uuid(&[
        "rule-check",
        &snapshot.id.0.to_string(),
        spec.rule_id,
        &version,
    ]));
    let artifact_sha256 = canonical_sha256(&CheckArtifact {
        rule_id: spec.rule_id,
        rule_version: spec.rule_version,
        status: spec.status_label,
        code_refs: &spec.code_refs,
        conditions: &spec.conditions,
        limitations: &spec.limitations,
    })
    .ok()?;
    Some(Evidence {
        schema_version: SchemaVersion,
        id,
        kind: spec.kind,
        source_snapshot_id: snapshot.id.clone(),
        producer: Producer {
            name: "sych-rule-check".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            config_hash: None,
        },
        binding: EvidenceBinding {
            kind: BindingKind::Source,
            head_oid: Some(snapshot.head.clone()),
            target_tip_oid: Some(snapshot.target_tip.clone()),
            tested_oid: None,
            environment_id: None,
        },
        validity: Validity::Valid,
        completeness: spec.completeness,
        trust_class: TrustClass::DerivedLocal,
        artifact_sha256,
        code_refs: spec.code_refs,
        limitations: spec.limitations,
        observed_at: now,
    })
}

pub(super) fn dedup_violations(violations: Vec<(CodeRef, String)>) -> (Vec<CodeRef>, Vec<String>) {
    let mut refs: Vec<CodeRef> = Vec::new();
    let mut conditions: Vec<String> = Vec::new();
    for (r, cond) in violations {
        if !refs.iter().any(|existing| {
            existing.side == r.side
                && existing.path == r.path
                && existing.start_line == r.start_line
                && existing.end_line == r.end_line
        }) {
            refs.push(r);
        }

        if !conditions.contains(&cond) {
            conditions.push(cond);
        }
    }
    refs.sort_by(|a, b| {
        (&a.path, a.start_line, a.end_line).cmp(&(&b.path, b.start_line, b.end_line))
    });
    (refs, conditions)
}

fn preference_action(check: &RuleCheck, rule_id: &str, language: ReviewLanguage) -> String {
    match (check, language) {
        (
            RuleCheck::Syntax {
                rule: SyntaxCheck::BlankLineAfterIf,
            },
            ReviewLanguage::Ru,
        ) => {
            "Добавьте пустую строку после закрывающей скобки оператора `if` перед следующим оператором.".to_owned()
        }
        (
            RuleCheck::Syntax {
                rule: SyntaxCheck::BlankLineAfterIf,
            },
            ReviewLanguage::En,
        ) => "Insert a blank line after the closing brace of the `if` statement.".to_owned(),
        (_, ReviewLanguage::Ru) => {
            format!("Приведите код в соответствие с предпочтением `{rule_id}`.")
        }
        (_, ReviewLanguage::En) => format!("Update the code to follow preference `{rule_id}`."),
    }
}

pub(super) fn preference_findings(
    pref: &PlannedPreference,
    check: &RuleCheck,
    violations: Vec<(CodeRef, String)>,
    extra_limitations: &[String],
    evidence_ids: &[EvidenceId],
    language: ReviewLanguage,
) -> Vec<Finding> {
    let (refs, all_conditions) = dedup_violations(violations);
    let mut by_path: BTreeMap<RepoPath, Vec<CodeRef>> = BTreeMap::new();
    for r in refs {
        by_path.entry(r.path.clone()).or_default().push(r);
    }

    let category = match check {
        RuleCheck::Syntax { .. } => FindingCategory::Nit,
        RuleCheck::ForbidEdge { .. }
        | RuleCheck::ForbidSymbol { .. }
        | RuleCheck::Effect { .. } => FindingCategory::Improvement,
    };
    let severity = match pref.severity_on_violation {
        Some(RuleSeverity::Info) => Severity::Info,
        _ => Severity::Low,
    }
    .min(Severity::Low);
    let scope = pref
        .review_unit_ids
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let suggested_action = preference_action(check, &pref.rule_id, language);
    let consequence = pref
        .rationale
        .clone()
        .unwrap_or_else(|| pref.statement.clone());

    let mut out = Vec::new();
    for (path, anchors) in by_path {
        let path_conds: Vec<String> = all_conditions
            .iter()
            .filter(|c| c.contains(path.as_str()))
            .cloned()
            .collect();
        let triggering_conditions = if path_conds.is_empty() {
            all_conditions.clone()
        } else {
            path_conds
        };
        let mut limitations = pref.limitations.clone();
        for lim in extra_limitations {
            if !limitations.contains(lim) {
                limitations.push(lim.clone());
            }
        }

        let fingerprint = sha256(
            format!(
                "preference\0{}\0{}\0{}",
                pref.rule_id,
                pref.rule_version,
                path.as_str()
            )
            .as_bytes(),
        );
        out.push(Finding {
            id: FindingId(derived_uuid(&["finding", &fingerprint.to_string()])),
            category,
            severity,
            support: Support::Preference,
            title: format!("{}: {}", pref.rule_id, pref.rule_title),
            explanation: pref.statement.clone(),
            triggering_conditions,
            consequence: consequence.clone(),
            anchors,
            evidence_ids: evidence_ids.to_vec(),
            rule_id: Some(pref.rule_id.clone()),
            obligation_ids: Vec::new(),
            suggested_action: suggested_action.clone(),
            validation_expectation: pref.statement.clone(),
            fingerprint,
            predecessor_finding_id: None,
            lifecycle: Lifecycle::Open,
            scope: scope.clone(),
            limitations,
            suggested_change: None,
            also: Vec::new(),
            proposed_by: Vec::new(),
            invariant: None,
            kept_check: None,
            revision_link: None,
        });
    }
    out
}
