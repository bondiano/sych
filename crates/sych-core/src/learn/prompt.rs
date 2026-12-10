//! The one `config learn` call: cluster summaries and rationales as DATA, candidate `.sych/`
//! entries back, each citing the findings it generalizes.

use std::fmt::Write as _;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::Cluster;
use crate::analysis::history::clean_field;
use crate::config::{Effect, EffectKind, Rule, RuleKind};
use crate::model::{DataBlock, Prompt};

pub const LEARN: &str = "config-learn@1";
/// Findings of one cluster quoted in the prompt.
const MAX_QUOTED: usize = 6;

/// What the model proposes; an empty list is a normal answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LearnAnswer {
    pub candidates: Vec<Candidate>,
}

/// One proposed entry: exactly one of `rule` or `effect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Candidate {
    /// The cluster it generalizes, e.g. `c1`.
    pub cluster: String,
    /// Ids of that cluster's findings it covers.
    pub finding_ids: Vec<i64>,
    #[serde(default)]
    pub rule: Option<LearnedRule>,
    #[serde(default)]
    pub effect: Option<LearnedEffect>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LearnedRule {
    /// UPPER-CASE letters, digits and `-`, new to the policy.
    pub id: String,
    pub title: String,
    pub kind: RuleKind,
    /// What the code must do, as a reviewer checks it.
    pub statement: String,
    /// Why, from the findings and rationales.
    pub rationale: String,
    /// Path globs the rule applies to.
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LearnedEffect {
    pub id: String,
    /// `rust`, `go`, `typescript`, `javascript` or `python`.
    pub language: String,
    /// The called symbol, e.g. `sqlx::query` or `OrderRepo::save`.
    pub symbol: String,
    pub effect_kind: EffectKind,
}

fn quoted(c: &Cluster) -> String {
    let mut text = String::new();
    for f in c.findings.iter().take(MAX_QUOTED) {
        let title = clean_field(&f.title);
        let _ = write!(text, "- finding {} [{}] {}: {title}", f.id, f.state, f.path);
        match f.rationale.as_deref().map(clean_field) {
            Some(r) if !r.is_empty() => {
                let _ = writeln!(text, " | rationale: {r}");
            }
            _ => text.push('\n'),
        }
    }
    if c.findings.len() > MAX_QUOTED {
        let rest: Vec<String> = (c.findings[MAX_QUOTED..].iter())
            .map(|f| f.id.to_string())
            .collect();
        let _ = writeln!(text, "- also findings {}", rest.join(", "));
    }

    text
}

/// The call for `clusters` against the current policy's `rules` and `effects`.
pub fn prompt(clusters: &[Cluster], rules: &[Rule], effects: &[Effect]) -> Prompt {
    let mut policy = String::new();
    for r in rules {
        let _ = writeln!(policy, "- rule {}: {}", r.id, clean_field(&r.title));
    }
    for e in effects {
        let _ = writeln!(
            policy,
            "- effect {}: {}",
            e.id,
            clean_field(&e.matcher.symbol)
        );
    }
    if policy.is_empty() {
        policy.push_str("(no rules or effects yet)\n");
    }

    let mut data = vec![DataBlock {
        label: "current policy".into(),
        content: policy,
    }];
    data.extend(clusters.iter().map(|c| DataBlock {
        label: format!(
            "cluster {}: {:?} findings under {} ({} on {} changes)",
            c.id,
            c.category,
            c.glob,
            c.findings.len(),
            c.changes
        ),
        content: quoted(c),
    }));
    Prompt {
        template: LEARN.into(),
        role: "You maintain the review policy of one repository for Sych, a code review tool. \
               Sych reviews each change against `.sych/rules.yaml` (rules: an `invariant` the \
               code must keep, or a `preference` of convention) and `.sych/effects.yaml` \
               (calls with a side effect: a database write, an event, a network call…)."
            .into(),
        output_contract: "Reply with only a JSON object {\"candidates\": [...]}. Each candidate \
                          names its `cluster`, the `finding_ids` of that cluster it generalizes, \
                          and exactly one of `rule` or `effect`. An empty list is a normal \
                          answer."
            .into(),
        rules: vec![
            "Propose an entry only for a pattern a cluster shows more than once, never for one \
             finding, and at most one entry per cluster."
                .into(),
            "RESOLVED findings are claims authors fixed: a convention worth a `preference` rule \
             (an `invariant` only when breaking it is a defect), whose statement says what code \
             must do."
                .into(),
            "DISMISSED findings carry the author's rationale for rejecting the claim: propose a \
             rule stating the accepted practice, or an effect when the rationales name a call's \
             side effect; propose nothing when the rationales disagree or are one-off."
                .into(),
            "Scope a rule's `paths` to where its findings are (the cluster's directory glob). \
             Ids are UPPER-CASE letters, digits and `-`, and never reuse an id of the current \
             policy."
                .into(),
        ],
        task: "Propose `.sych/` entries for the recurring clusters of settled findings below."
            .into(),
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::super::clusters;
    use super::super::tests::settled;
    use super::*;

    #[test]
    fn the_prompt_quotes_clusters_and_rationales_as_data() {
        let findings: Vec<_> = (0..8)
            .map(|i| settled(i, i % 2, "src/db/a.rs", "Connection error is not retried"))
            .collect();
        let p = prompt(&clusters(&findings, 3), &[], &[]);
        assert_eq!(p.data.len(), 2);
        assert_eq!(p.data[0].content, "(no rules or effects yet)\n");
        assert!(
            p.data[1]
                .label
                .starts_with("cluster c1: Defect findings under src/db/**")
        );
        let quoted = &p.data[1].content;
        assert!(
            quoted.contains("- finding 0 [DISMISSED] src/db/a.rs: Connection error is not retried | rationale: the pool retries it\n"),
            "{quoted}"
        );
        assert!(quoted.ends_with("- also findings 6, 7\n"), "{quoted}");
    }
}
