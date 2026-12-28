//! Deterministic conflict detection between human review comments and overlap detection against
//! existing `.sych/rules.yaml` rules.

use std::collections::BTreeSet;

use super::human::{
    ConflictNotice, HumanCluster, HumanReviewComment, OverlapNotice, compatible_glob,
    strip_non_prose, topic_tokens,
};
use crate::config::Rule;
use crate::glob_match;
use crate::secrets::redact;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Polarity {
    Require,
    Forbid,
}

type DirectiveClause = (Polarity, BTreeSet<String>);

fn clause_polarity(clause: &str) -> Option<Polarity> {
    let lowered = clause.to_ascii_lowercase();
    let words: Vec<&str> = lowered
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return None;
    }

    let has_negative_phrase = lowered.contains("do not")
        || lowered.contains("should not")
        || lowered.contains("must not")
        || lowered.contains("stop using")
        || words.iter().any(|w| {
            matches!(
                *w,
                "never"
                    | "avoid"
                    | "forbid"
                    | "forbidden"
                    | "prohibit"
                    | "prohibited"
                    | "ban"
                    | "banned"
                    | "don't"
                    | "dont"
                    | "shouldn't"
                    | "shouldnt"
                    | "mustn't"
                    | "mustnt"
                    | "cannot"
                    | "can't"
                    | "cant"
                    | "disable"
                    | "remove"
                    | "no"
            )
        });
    if has_negative_phrase {
        return Some(Polarity::Forbid);
    }

    let has_positive = words.iter().any(|w| {
        matches!(
            *w,
            "always"
                | "must"
                | "should"
                | "require"
                | "required"
                | "ensure"
                | "enforce"
                | "prefer"
                | "use"
                | "add"
                | "keep"
                | "enable"
                | "allow"
                | "wrap"
        )
    });
    has_positive.then_some(Polarity::Require)
}

fn comment_clauses(body: &str) -> Vec<DirectiveClause> {
    let redacted = redact(body);
    let prose = strip_non_prose(&redacted);
    prose
        .split(['.', ';', '\n', '!', '?'])
        .filter_map(|clause| {
            let pol = clause_polarity(clause)?;
            let tokens = topic_tokens(clause);
            (tokens.len() >= 2).then_some((pol, tokens))
        })
        .collect()
}

fn shared_terms(a: &BTreeSet<String>, b: &BTreeSet<String>) -> Vec<String> {
    let mut terms: Vec<String> = a
        .iter()
        .filter(|left| {
            let left_chars: Vec<char> = left.chars().collect();
            b.iter().any(|right| {
                if *left == right {
                    return true;
                }

                let right_chars: Vec<char> = right.chars().collect();
                left_chars.len() >= 5
                    && right_chars.len() >= 5
                    && left_chars[..5] == right_chars[..5]
            })
        })
        .cloned()
        .collect();
    terms.sort();
    terms.dedup();
    terms
}

pub(super) fn detect_conflicts(clusters: &[HumanCluster]) -> Vec<ConflictNotice> {
    let mut conflicts = Vec::new();
    for cluster in clusters {
        let clauses: Vec<(&HumanReviewComment, Vec<DirectiveClause>)> = cluster
            .comments
            .iter()
            .map(|c| (c, comment_clauses(&c.body)))
            .collect();
        'cluster: for i in 0..clauses.len() {
            for j in (i + 1)..clauses.len() {
                let (ca, la) = &clauses[i];
                let (cb, lb) = &clauses[j];
                if ca.pr_number == cb.pr_number {
                    continue;
                }

                for (pa, ta) in la {
                    for (pb, tb) in lb {
                        if pa != pb {
                            let terms = shared_terms(ta, tb);
                            if terms.len() >= 2 {
                                conflicts.push(ConflictNotice {
                                    cluster_id: cluster.id.clone(),
                                    comment_a_id: ca.id,
                                    comment_a_pr: ca.pr_number,
                                    comment_a_permalink: ca.permalink.clone(),
                                    comment_b_id: cb.id,
                                    comment_b_pr: cb.pr_number,
                                    comment_b_permalink: cb.permalink.clone(),
                                    shared_terms: terms,
                                });
                                break 'cluster;
                            }
                        }
                    }
                }
            }
        }
    }
    conflicts
}

fn paths_overlap_rule(paths: &BTreeSet<String>, glob: &str, rule: &Rule) -> bool {
    if rule.applies_to.paths.is_empty() {
        return true;
    }

    let sample_from_glob = glob.strip_suffix("/**").map(|d| format!("{d}/_sample"));
    rule.applies_to.paths.iter().any(|rule_glob| {
        paths.iter().any(|p| glob_match(rule_glob, p))
            || sample_from_glob
                .as_deref()
                .is_some_and(|s| glob_match(rule_glob, s))
            || compatible_glob(rule_glob, glob).is_some()
    })
}

pub(super) fn rule_overlaps_existing(
    cluster_id: &str,
    proposed_rule_id: Option<&str>,
    paths: &BTreeSet<String>,
    glob: &str,
    tokens: &BTreeSet<String>,
    existing_rules: &[Rule],
) -> Vec<OverlapNotice> {
    let mut overlaps = Vec::new();
    for existing in existing_rules {
        if proposed_rule_id == Some(existing.id.as_str()) {
            continue;
        }

        if !paths_overlap_rule(paths, glob, existing) {
            continue;
        }

        let existing_tokens = topic_tokens(&format!("{} {}", existing.title, existing.statement));
        let shorter = tokens.len().min(existing_tokens.len());
        if shorter < 2 {
            continue;
        }

        let shared = shared_terms(tokens, &existing_tokens);
        if shared.len() >= 2 && shared.len() * 100 >= shorter * 35 {
            overlaps.push(OverlapNotice {
                cluster_id: cluster_id.to_owned(),
                proposed_rule_id: proposed_rule_id.map(str::to_owned),
                existing_rule_id: existing.id.clone(),
                existing_rule_title: existing.title.clone(),
                shared_terms: shared,
            });
        }
    }
    overlaps
}
