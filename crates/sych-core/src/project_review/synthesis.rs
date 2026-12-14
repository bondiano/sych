//! Advisory synthesis pass over verified findings and static facts (no source code).
//! Groups findings into prioritized themes citing finding IDs only; never adds claims or
//! changes the verdict or coverage.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{ProjectReviewMeta, ProjectSynthesis, SynthesisTheme};
use crate::model::{DataBlock, Prompt};
use crate::{FindingId, ReviewResult, RunFacts, neutralize_prose, ordered_findings};

pub const PROJECT_SYNTHESIS: &str = "project_synthesis@1";

/// Maximum findings passed to the synthesis call to keep the prompt bounded.
const MAX_SYNTHESIS_FINDINGS: usize = 80;
/// Maximum themes accepted from a synthesis reply.
const MAX_THEMES: usize = 6;

/// Model reply for one prioritized advice theme.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SynthesisThemeDraft {
    pub title: String,
    pub priority: u32,
    /// Local finding identifiers `f-N` from the findings block.
    pub finding_ids: Vec<String>,
    pub recommendation: String,
}

/// Model reply for the bounded synthesis call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectSynthesisDraft {
    pub summary: String,
    pub themes: Vec<SynthesisThemeDraft>,
}

/// Builds the `project_synthesis@1` prompt over verified findings and static-fact counts (no
/// source code) along with the local `f-N -> FindingId` map for strict validation.
pub fn synthesis_prompt(
    result: &ReviewResult,
    facts: &RunFacts,
    meta: &ProjectReviewMeta,
) -> (Prompt, BTreeMap<String, FindingId>) {
    let mut id_map = BTreeMap::new();
    let mut findings_text = String::new();
    let ordered = ordered_findings(&result.findings);
    for (idx, finding) in ordered.iter().take(MAX_SYNTHESIS_FINDINGS).enumerate() {
        let local = format!("f-{}", idx + 1);
        id_map.insert(local.clone(), finding.id);
        let loc = finding.anchors.first().map_or_else(
            || finding.scope.clone(),
            |a| format!("{}:{}", a.path, a.start_line),
        );
        let rule = finding.rule_id.as_deref().unwrap_or("-");
        let _ = writeln!(
            findings_text,
            "- {local} [{:?} {:?} rule={rule}] ({loc}): {} | consequence: {} | action: {}",
            finding.severity,
            finding.category,
            neutralize_prose(&finding.title),
            neutralize_prose(&finding.consequence),
            neutralize_prose(&finding.suggested_action),
        );
    }
    if ordered.len() > MAX_SYNTHESIS_FINDINGS {
        let _ = writeln!(
            findings_text,
            "({} additional lower-priority findings omitted)",
            ordered.len() - MAX_SYNTHESIS_FINDINGS
        );
    }

    let mut static_text = String::new();
    let _ = writeln!(
        static_text,
        "Selected files for model review: {} (carried forward from prior runs: {}, unreviewed/excluded: {})",
        meta.selected.len(),
        meta.carried_forward.len(),
        result.excluded_or_unreviewed.len()
    );
    let arch_findings: usize = facts.architecture.iter().map(|a| a.findings.len()).sum();
    let lint_findings: usize = facts.lint.iter().map(|l| l.diagnostics.len()).sum();
    let db_findings: usize = facts.db_schema.iter().map(|d| d.findings.len()).sum();
    let _ = writeln!(
        static_text,
        "Static facts: architecture projects={} (findings={arch_findings}), linters={} (diagnostics={lint_findings}), schema_lint={} (findings={db_findings})",
        facts.architecture.len(),
        facts.lint.len(),
        facts.db_schema.len()
    );
    for arch in &facts.architecture {
        let _ = writeln!(
            static_text,
            "- architecture {:?} {}: status={:?}, findings={}",
            arch.language,
            arch.project,
            arch.status,
            arch.findings.len()
        );
    }

    let prompt = Prompt {
        template: PROJECT_SYNTHESIS.into(),
        role: "You are an engineering advisor summarizing verified findings from a project code \
               review into a few prioritized remediation themes. Your output is advisory only."
            .into(),
        output_contract:
            "Reply with one JSON object {\"summary\": string, \"themes\": [{\"title\": \
                          string, \"priority\": integer, \"finding_ids\": [\"f-N\"], \
                          \"recommendation\": string}]}."
                .into(),
        rules: vec![
            "Group the verified findings into at most 6 concrete themes ordered by priority \
             (1 = fix first), explaining what to fix first and why."
                .into(),
            "Cite only the `f-N` ids listed in the verified findings block. Never invent new \
             defects, claims, file paths, or finding ids."
                .into(),
            "Every theme must cite at least one listed `f-N` id. Never claim to change the \
             review verdict, severity, or coverage."
                .into(),
            "Keep summary to 1-2 sentences and each theme recommendation to 1-2 concrete \
             sentences."
                .into(),
            result.language.instruction().to_owned(),
        ],
        task: "Synthesize the verified findings and static-fact counts below into prioritized \
               advisory themes."
            .into(),
        data: vec![
            DataBlock {
                label: "verified findings (cite only these f-N ids)".into(),
                content: findings_text,
            },
            DataBlock {
                label: "static facts summary (no source code)".into(),
                content: static_text,
            },
        ],
    };
    (prompt, id_map)
}

/// Validates model synthesis output: resolves only known `f-N` citations, drops ungrounded
/// themes, caps theme count, and marks the result explicitly advisory.
pub fn validate_synthesis(
    draft: ProjectSynthesisDraft,
    id_map: &BTreeMap<String, FindingId>,
) -> ProjectSynthesis {
    let mut dropped_citations: u32 = 0;
    let mut themes = Vec::new();
    for theme in draft.themes {
        let mut seen = BTreeSet::new();
        let mut resolved = Vec::new();
        for local in theme.finding_ids {
            match id_map.get(local.trim()) {
                Some(&id) if seen.insert(id) => resolved.push(id),
                Some(_) => {}
                None => dropped_citations = dropped_citations.saturating_add(1),
            }
        }
        let title = theme.title.trim();
        let recommendation = theme.recommendation.trim();
        if resolved.is_empty() || title.is_empty() || recommendation.is_empty() {
            continue;
        }

        themes.push(SynthesisTheme {
            title: title.to_owned(),
            priority: theme.priority.max(1),
            finding_ids: resolved,
            recommendation: recommendation.to_owned(),
        });
    }
    themes.sort_by(|a, b| (a.priority, &a.title).cmp(&(b.priority, &b.title)));
    themes.truncate(MAX_THEMES);
    for (idx, theme) in themes.iter_mut().enumerate() {
        theme.priority = u32::try_from(idx + 1).unwrap_or(u32::MAX);
    }

    ProjectSynthesis {
        advisory: true,
        summary: draft.summary.trim().to_owned(),
        themes,
        dropped_citations,
    }
}
