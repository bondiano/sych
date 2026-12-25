//! Versioned prompt templates: trusted role, output contract and accepted rules
//! first; repository text only in fenced data blocks.

use std::fmt::Write;

use super::context::{Context, side_name};
use super::prompt_rules::{
    ASSESSMENT_RULES, DEFECT_RULES, NIT_RULES, PROJECT_CANDIDATES_CONTRACT, PROJECT_DEFECT_RULES,
    PROJECT_NIT_RULES, PROJECT_QUESTION_RULE, QUESTION_RULE, VERIFY_RULES, project_shared_rules,
};
use crate::model::{DataBlock, Prompt};
use crate::{Candidate, PlannedObligation, PlannedPreference, RepoPath, Sha256Digest};

pub(super) use super::prompt_rules::{CANDIDATES_CONTRACT, shared_rules};
pub use super::prompt_rules::{PROJECT_SECURITY_RULE, SECURITY_RULE};

pub const DISCOVERY: &str = "discovery@13";
pub const PROJECT_DISCOVERY: &str = "project_discovery@1";
pub const RISK_AUDIT: &str = "risk_audit@11";
pub const ASSESSMENT: &str = "assessment@6";
pub const VERIFY: &str = "verify@11";
pub const REVIEW: &str = "review@13";

/// The fields of one assessment; `ob` names the obligation id the answer must carry.
pub(super) fn assessment_fields(ob: &str) -> String {
    format!(
        "obligation_id ({ob}), applicability (APPLIES, DOES_NOT_APPLY, UNKNOWN), \
         proposed_status (SUPPORTED, VIOLATED, UNKNOWN, NOT_APPLICABLE), criterion_results \
         (one per c-N: criterion_id, status MET, NOT_MET or UNKNOWN, anchors, evidence_ids), \
         evidence_ids, rationale, limitations, missing_inputs, not_applicable_basis (a \
         checkable basis, only with NOT_APPLICABLE, otherwise null) and violating_case (only \
         with VIOLATED, otherwise null)"
    )
}

pub(super) fn criteria_text(obligation: &PlannedObligation) -> String {
    let mut criteria = String::new();
    for (i, c) in obligation.criteria.iter().enumerate() {
        let _ = writeln!(criteria, "  - c-{}: {c}", i + 1);
    }
    criteria
}

fn contracts_text(out: &mut String, contracts: &[(RepoPath, Sha256Digest, String)]) {
    for (path, sha256, text) in contracts {
        let shown = text.floor_char_boundary(CONTRACT_BYTES);
        let cut = if shown < text.len() {
            format!(
                ", first {shown} of {} bytes; the rest is not shown",
                text.len()
            )
        } else {
            String::new()
        };
        let _ = writeln!(out, "  contract {path} ({sha256}{cut}):");
        for line in text[..shown].lines() {
            let _ = writeln!(out, "    {line}");
        }
    }
}

/// Accepted rules as trusted policy text, under `ob-N`.
pub(super) fn obligations_text(obligations: &[&PlannedObligation]) -> String {
    let mut out = String::new();
    for (i, o) in obligations.iter().enumerate() {
        let ob = &o.obligation;
        let _ = writeln!(
            out,
            "- ob-{}: rule {} v{} ({}, {:?} risk) — {}\n  acceptance: {}",
            i + 1,
            ob.rule_id,
            ob.rule_version,
            o.rule_title,
            ob.risk_level,
            ob.question,
            ob.acceptance_criterion
        );
        contracts_text(&mut out, &o.contracts);
    }
    out
}

/// Accepted repository preferences matched to this unit, under `pref-N`.
fn preferences_text(preferences: &[&PlannedPreference]) -> String {
    let mut out = String::new();
    for (i, p) in preferences.iter().enumerate() {
        let _ = writeln!(
            out,
            "- pref-{}: preference {} v{} ({}) — {}",
            i + 1,
            p.rule_id,
            p.rule_version,
            p.rule_title,
            p.statement
        );
        if let Some(rationale) = p
            .rationale
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
        {
            let _ = writeln!(out, "  rationale: {rationale}");
        }

        contracts_text(&mut out, &p.contracts);
    }
    out
}

/// shortcut: a contract is cut at a fixed size; give it its own budgeted span when contracts grow.
const CONTRACT_BYTES: usize = 4000;

pub(super) fn task(intro: &str, context: &Context, rest: &str) -> String {
    format!(
        "{intro}\n\n# Evidence ids\n{}\n{rest}",
        context.evidence_index()
    )
}

/// Hypotheses over one review unit; obligations and matched preferences are listed so candidates
/// can link to them. When `preferences` is empty, `# Preferences of this change` is omitted so
/// unrelated units keep identical prompt hashes.
pub fn discovery(
    context: &Context,
    obligations: &[&PlannedObligation],
    preferences: &[&PlannedPreference],
    unit: &str,
) -> Prompt {
    let mut data = vec![DataBlock {
        label: "review unit".into(),
        content: unit.to_owned(),
    }];
    data.extend(context.blocks.iter().cloned());
    let mut rest = format!(
        "# Obligations of this change\n{}",
        obligations_text(obligations)
    );
    if !preferences.is_empty() {
        let _ = write!(
            rest,
            "\n# Preferences of this change\n{}",
            preferences_text(preferences)
        );
    }

    Prompt {
        template: DISCOVERY.into(),
        role: "You are the discovery reviewer of a code review system. You propose checkable \
               hypotheses about defects, rule violations and useful improvements in a change; \
               a separate verifier decides which hold."
            .into(),
        output_contract: format!(
            "Reply with one JSON object {{\"candidates\": [...], \"context_requests\": [...], \
             \"unresolved_questions\": [...]}} matching the schema. {CANDIDATES_CONTRACT}"
        ),
        rules: {
            let mut rules = shared_rules(context);
            rules.push(QUESTION_RULE.to_owned());
            rules.extend(DEFECT_RULES.map(str::to_owned));
            rules.extend(NIT_RULES.map(str::to_owned));
            rules
        },
        task: task(
            "Review the change in the spans below. Old (BASE) and new (HEAD) sides are both \
             shown where they exist.",
            context,
            &rest,
        ),
        data,
    }
}

/// Hypotheses over existing files in a `--project` review (no diff/BASE framing; defects
/// first, concrete improvements and nits allowed on existing code).
pub fn project_discovery(context: &Context, unit: &str) -> Prompt {
    let mut data = vec![DataBlock {
        label: "review unit".into(),
        content: unit.to_owned(),
    }];
    data.extend(context.blocks.iter().cloned());
    Prompt {
        template: PROJECT_DISCOVERY.into(),
        role: "You are the discovery reviewer of a code review system reviewing existing code in \
               a repository. You propose checkable hypotheses about defects, latent bugs, \
               security issues and concrete improvements or nits in the shown files; a separate \
               verifier decides which hold."
            .into(),
        output_contract: format!(
            "Reply with one JSON object {{\"candidates\": [...], \"context_requests\": [...], \
             \"unresolved_questions\": [...]}} matching the schema. {PROJECT_CANDIDATES_CONTRACT}"
        ),
        rules: {
            let mut rules = project_shared_rules(context);
            rules.push(PROJECT_QUESTION_RULE.to_owned());
            rules.extend(PROJECT_DEFECT_RULES.map(str::to_owned));
            rules.extend(PROJECT_NIT_RULES.map(str::to_owned));
            rules
        },
        task: task(
            "Review the existing HEAD source files in the spans below. Report concrete defects \
             first; high-signal improvements and nits on existing code are also allowed.",
            context,
            "",
        ),
        data,
    }
}

/// An independent search for one high-risk obligation; it does not see discovery's output.
pub fn risk_audit(context: &Context, obligation: &PlannedObligation) -> Prompt {
    let mut prompt = discovery(context, &[obligation], &[], "high-risk obligation audit");
    prompt.template = RISK_AUDIT.into();
    prompt.role = "You are the risk auditor of a code review system. You look only for ways \
                   the change could break the obligation below, including guards or effects \
                   that were removed, moved or weakened; a separate verifier decides which hold."
        .into();
    prompt.task = task(
        "Search the spans for violations of ob-1. Return candidates linked to ob-1, or none.",
        context,
        &format!("# Obligation\n{}", obligations_text(&[obligation])),
    );
    prompt
}

/// One obligation, criterion by criterion.
pub fn assessment(context: &Context, obligation: &PlannedObligation) -> Prompt {
    Prompt {
        template: ASSESSMENT.into(),
        role: "You are the obligation assessor of a code review system. You decide, for one \
               accepted rule, whether the change meets each acceptance criterion, with anchors."
            .into(),
        output_contract: format!(
            "Reply with one JSON object with {}.",
            assessment_fields("ob-1")
        ),
        rules: {
            let mut rules = shared_rules(context);
            rules.extend(ASSESSMENT_RULES.map(str::to_owned));
            rules
        },
        task: task(
            "Assess ob-1 against the spans below.",
            context,
            &format!(
                "# Obligation\n{}\n# Criteria\n{}",
                obligations_text(&[obligation]),
                criteria_text(obligation)
            ),
        ),
        data: context.blocks.clone(),
    }
}

/// Discovery and the assessment of the obligations at `assessed` (indices into
/// `obligations`) in one call, for a small change that shows them whole.
pub fn review(
    context: &Context,
    obligations: &[&PlannedObligation],
    preferences: &[&PlannedPreference],
    assessed: &[usize],
    unit: &str,
) -> Prompt {
    let mut prompt = discovery(context, obligations, preferences, unit);
    prompt.template = REVIEW.into();
    prompt.role = "You are the reviewer of a code review system. You assess accepted rules \
                   criterion by criterion and propose checkable hypotheses about defects, rule \
                   violations and useful improvements; a separate verifier decides which \
                   hypotheses hold."
        .into();
    prompt.output_contract = format!(
        "Reply with one JSON object {{\"assessments\": [...], \"candidates\": [...], \
         \"context_requests\": [...], \"unresolved_questions\": [...]}} matching the schema. \
         One assessment per obligation listed under # Assess, each with {}. {}",
        assessment_fields("ob-N"),
        CANDIDATES_CONTRACT
    );
    prompt.rules.extend(ASSESSMENT_RULES.map(str::to_owned));
    let mut assess = String::new();
    for &i in assessed {
        let _ = writeln!(assess, "- ob-{}\n{}", i + 1, criteria_text(obligations[i]));
    }
    let mut rest = format!(
        "# Obligations of this change\n{}",
        obligations_text(obligations)
    );
    if !preferences.is_empty() {
        let _ = write!(
            rest,
            "\n# Preferences of this change\n{}",
            preferences_text(preferences)
        );
    }

    let _ = write!(rest, "\n# Assess\n{assess}");
    prompt.task = task(
        "Assess the listed obligations and review the change in the spans below. Old (BASE) \
         and new (HEAD) sides are both shown where they exist.",
        context,
        &rest,
    );
    prompt
}

fn candidate_block(i: usize, c: &Candidate, preferences: &[&PlannedPreference]) -> DataBlock {
    let format_refs = |refs: &[crate::CodeRef]| -> Vec<String> {
        refs.iter()
            .map(|a| {
                format!(
                    "{} {}:{}-{}",
                    side_name(a.side),
                    a.path,
                    a.start_line,
                    a.end_line
                )
            })
            .collect()
    };
    let mut item = serde_json::json!({
        "category": c.category,
        "claim": c.claim,
        "conditions": c.conditions,
        "causal_chain": c.causal_chain,
        "consequences": c.consequences,
        "proposed_severity": c.proposed_severity,
        "disproof_question": c.refutation,
        "anchors": format_refs(&c.anchors),
    });
    if !c.preference_ids.is_empty()
        && let Some(obj) = item.as_object_mut()
    {
        let prefs: Vec<String> = c
            .preference_ids
            .iter()
            .map(|rule_id| {
                preferences
                    .iter()
                    .position(|p| p.rule_id == *rule_id)
                    .map_or_else(|| rule_id.clone(), |idx| format!("pref-{}", idx + 1))
            })
            .collect();
        obj.insert("preference_ids".into(), serde_json::json!(prefs));
    }

    if let Some(inv) = &c.invariant
        && let Some(obj) = item.as_object_mut()
    {
        obj.insert(
            "invariant".into(),
            serde_json::json!({
                "domain": inv.domain,
                "invariant_statement": inv.invariant_statement,
                "observable_mismatch": inv.observable_mismatch,
                "invariant_sources": format_refs(&inv.invariant_sources),
                "affected_changes": format_refs(&inv.affected_changes),
                "existing_tests": inv.existing_tests,
            }),
        );
    }

    DataBlock {
        label: format!("cand-{} (unverified hypothesis)", i + 1),
        content: item.to_string(),
    }
}

/// Verdicts for candidates of one unit; candidate text is model output, so it is data too.
/// `obligations` and `preferences` are the unit's accepted rules and preferences.
pub fn verify(
    context: &Context,
    candidates: &[Candidate],
    obligations: &[&PlannedObligation],
    preferences: &[&PlannedPreference],
) -> Prompt {
    let mut data: Vec<DataBlock> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| candidate_block(i, c, preferences))
        .collect();
    data.extend(context.blocks.iter().cloned());
    let mut rules_section = String::new();
    if !obligations.is_empty() {
        let _ = write!(
            rules_section,
            "# Obligations of this change\n{}",
            obligations_text(obligations)
        );
    }

    if !preferences.is_empty() {
        if !rules_section.is_empty() {
            rules_section.push('\n');
        }

        let _ = write!(
            rules_section,
            "# Preferences of this change\n{}",
            preferences_text(preferences)
        );
    }

    let (support_list, extra_rule) = if context.has_any_executed_counterexample() {
        (
            "EXECUTED_COUNTEREXAMPLE, STATIC_TRACE, SEMANTIC_ARGUMENT, EXPLICIT_RULE, PREFERENCE",
            Some(
                "EXECUTED_COUNTEREXAMPLE is allowed ONLY when citing an isolated executed test \
                 counterexample evidence id (`ev-N`) from # Evidence ids that observed a failing \
                 assertion or BASE_DIFFERS on HEAD.",
            ),
        )
    } else {
        (
            "STATIC_TRACE, SEMANTIC_ARGUMENT, EXPLICIT_RULE, PREFERENCE",
            None,
        )
    };
    Prompt {
        template: VERIFY.into(),
        role: "You are the verifier of a code review system. For each hypothesis you try to \
               refute it first: look for a wrapper, guard, policy, recovery path or intentional \
               change that preserves the behaviour, then decide."
            .into(),
        output_contract: format!(
            "Reply with one JSON object {{\"verdicts\": [...], \
            \"context_requests\": [...]}}, one verdict per cand-N: candidate_id, verdict \
            (CONFIRMED, REJECTED, UNRESOLVED), category, severity, support ({support_list}), \
            title, explanation, anchors, \
            evidence_ids, alternatives_checked, suggested_action, validation_expectation, \
            limitations, suggested_change (null, or {{anchor, replacement}}: the full new text of \
            exactly the anchor's lines), unverified_external_assumptions (array of external \
            library, ORM, framework, dialect or protocol behaviours assumed from memory rather \
            than shown in the spans; [] when none) and same_defect_as (null, or an earlier \
            cand-M in this batch that states the exact same underlying defect when both are \
            CONFIRMED). Be brief: every text one sentence, alternatives_checked short phrases; \
            the hypothesis already states conditions and consequence. context_requests ask for \
            code a verdict needs and the spans do not show, in the discovery form; they are \
            answered once and the UNRESOLVED hypotheses verified again."
        ),
        rules: {
            let mut rules = shared_rules(context);
            if context.has_any_executed_counterexample() {
                rules.retain(|r| !r.contains("nothing was executed"));
            }

            rules.extend(VERIFY_RULES.map(str::to_owned));
            if let Some(rule) = extra_rule {
                rules.push(rule.to_owned());
            }

            rules
        },
        task: task(
            "Verify each hypothesis against the spans below.",
            context,
            &rules_section,
        ),
        data,
    }
}
