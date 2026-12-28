//! Validates structured proposals drafted from human review comments, enforces strict comment
//! provenance across distinct PRs, blocks secret leaks, checks `.sych/rules.yaml` with the
//! policy's own validators, and builds scope-coverage previews against historical PRs.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use super::human::{
    HistoricalChange, HumanCluster, OverlapNotice, ScopePreview, scope_preview, topic_tokens,
};
use super::human_analysis::rule_overlaps_existing;
use super::human_prompt::HumanLearnAnswer;
use super::prompt::LearnedRule;
use super::propose::{Appended, RuleEntry, Scope, append, rule, text, yaml};
use crate::analysis::history::clean_field;
use crate::config::{PolicyFiles, RepositoryPolicy, Rule, ServerConfig};
use crate::secrets::{Redactor, holds_secret, is_secret_path};

/// Validated outcome of proposing rules from human review comments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HumanProposal {
    /// Policy files that gained entries (`.sych/rules.yaml`).
    pub files: Vec<Appended>,
    pub accepted: Vec<String>,
    pub rejected: Vec<String>,
    /// Scope-coverage previews for each accepted rule (path filters only).
    pub previews: Vec<ScopePreview>,
    /// Overlaps between accepted rules and existing rules in `.sych/rules.yaml`.
    pub overlaps: Vec<OverlapNotice>,
}

fn contains_secret(redactor: &Redactor, value: &str) -> bool {
    holds_secret(value) || redactor.redact(value) != value
}

fn rule_secret_violation(redactor: &Redactor, r: &LearnedRule) -> Option<&'static str> {
    if contains_secret(redactor, &r.id) {
        return Some("id contains a secret-like value");
    }

    if contains_secret(redactor, &r.title) {
        return Some("title contains a secret-like value");
    }

    if contains_secret(redactor, &r.statement) {
        return Some("statement contains a secret-like value");
    }

    if contains_secret(redactor, &r.rationale) {
        return Some("rationale contains a secret-like value");
    }

    for path in &r.paths {
        if contains_secret(redactor, path) {
            return Some("paths contains a secret-like value");
        }

        if is_secret_path(path) {
            return Some("paths targets a secret path");
        }
    }
    None
}

fn safe_permalink(raw: &str) -> String {
    let cleaned = clean_field(raw);
    if cleaned.starts_with("https://") || cleaned.starts_with("http://") {
        cleaned
    } else {
        String::new()
    }
}

fn provenance_comment(cluster_id: &str, permalinks: &[(u64, String)]) -> String {
    let mut out =
        format!("# derived from human review comments (sych config learn, cluster {cluster_id})");
    for (pr, url) in permalinks {
        if url.is_empty() {
            let _ = write!(out, "\n# - PR #{pr}");
        } else {
            let _ = write!(out, "\n# - PR #{pr}: {url}");
        }
    }
    out
}

struct VerifiedCitations {
    ids: Vec<u64>,
    distinct_prs: BTreeSet<u64>,
    permalinks: Vec<(u64, String)>,
}

fn verify_citations(
    cluster: &HumanCluster,
    raw_ids: &[u64],
    what: &str,
) -> Result<VerifiedCitations, String> {
    if raw_ids.is_empty() {
        return Err(format!(
            "{what} (cluster {}): cites no comment ids",
            cluster.id
        ));
    }

    let invalid_ids: Vec<String> = raw_ids
        .iter()
        .copied()
        .filter(|id| !cluster.comments.iter().any(|c| c.id == *id))
        .map(|id| id.to_string())
        .collect();
    if !invalid_ids.is_empty() {
        return Err(format!(
            "{what} (cluster {}): cites fabricated or foreign comment id(s) {}",
            cluster.id,
            invalid_ids.join(", ")
        ));
    }

    let mut ids = raw_ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    let cited_comments: Vec<_> = ids
        .iter()
        .filter_map(|id| cluster.comments.iter().find(|c| c.id == *id))
        .collect();
    let distinct_prs: BTreeSet<u64> = cited_comments.iter().map(|c| c.pr_number).collect();
    if distinct_prs.len() < 2 {
        return Err(format!(
            "{what} (cluster {}): cited comments must span at least two distinct pull requests",
            cluster.id
        ));
    }

    let permalinks = cited_comments
        .iter()
        .map(|c| (c.pr_number, safe_permalink(&c.permalink)))
        .collect();
    Ok(VerifiedCitations {
        ids,
        distinct_prs,
        permalinks,
    })
}

fn record_accepted(
    out: &mut HumanProposal,
    cluster: &HumanCluster,
    built: &Rule,
    cited: VerifiedCitations,
    existing_rules: &[Rule],
    history: &[HistoricalChange],
) {
    let id_list = cited
        .ids
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let pr_list = cited
        .distinct_prs
        .iter()
        .map(|pr| format!("#{pr}"))
        .collect::<Vec<_>>()
        .join(", ");
    out.accepted.push(format!(
        "rule {} from cluster {} (comments {id_list} across PRs {pr_list})",
        built.id, cluster.id
    ));

    let rule_tokens = topic_tokens(&format!("{} {}", built.title, built.statement));
    let rule_glob = built
        .applies_to
        .paths
        .first()
        .map_or(cluster.glob.as_str(), String::as_str);
    out.overlaps.extend(rule_overlaps_existing(
        &cluster.id,
        Some(&built.id),
        &cluster.paths,
        rule_glob,
        &rule_tokens,
        existing_rules,
    ));
    out.previews
        .push(scope_preview(built, &cluster.id, cited.permalinks, history));
}

/// Checks each candidate in `answer` against `clusters` and the current `.sych/` policy one at a
/// time. Any fabricated or foreign comment id, single-PR citation, secret-like value, or policy
/// validation error invalidates that candidate and leaves the rest untouched.
pub fn propose_human(
    files: &PolicyFiles,
    server: &ServerConfig,
    current: &RepositoryPolicy,
    clusters: &[HumanCluster],
    answer: &HumanLearnAnswer,
    history: &[HistoricalChange],
) -> HumanProposal {
    let owner = current.rules.first().map_or("maintainers", |r| &r.owner);
    let policy = &current.config.policy;
    let redactor = server
        .redaction
        .redactor()
        .unwrap_or_else(|_| Redactor::builtin().clone());
    let mut trial = files.clone();
    let mut rules = current.rules.clone();
    let mut accepted_clusters = BTreeSet::new();
    let mut out = HumanProposal::default();

    for candidate in &answer.candidates {
        let Some(cluster) = clusters.iter().find(|c| c.id == candidate.cluster) else {
            out.rejected.push(format!(
                "cluster `{}`: not a cluster that was sent",
                clean_field(&candidate.cluster)
            ));
            continue;
        };
        if accepted_clusters.contains(&cluster.id) {
            out.rejected.push(format!(
                "cluster {}: already has an accepted rule candidate",
                cluster.id
            ));
            continue;
        }

        if let Some(reason) = rule_secret_violation(&redactor, &candidate.rule) {
            out.rejected.push(format!(
                "cluster {}: rejected because rule {reason}",
                cluster.id
            ));
            continue;
        }

        let built = rule(&candidate.rule, &cluster.glob, owner);
        let what = format!("rule {}", built.id);
        let cited = match verify_citations(cluster, &candidate.comment_ids, &what) {
            Ok(cited) => cited,
            Err(reason) => {
                out.rejected.push(reason);
                continue;
            }
        };

        let entry = yaml(&RuleEntry {
            id: &built.id,
            version: built.version,
            title: &built.title,
            kind: built.kind,
            required: built.required,
            owner: &built.owner,
            applies_to: Scope {
                paths: &built.applies_to.paths,
            },
            statement: &built.statement,
            rationale: built.rationale.as_deref(),
        });
        let comment = provenance_comment(&cluster.id, &cited.permalinks);
        let path = &policy.rules_file;
        let Some(after) = append(&text(&trial, path), "rules", &comment, &entry) else {
            out.rejected.push(format!(
                "{what}: `rules:` in {path} is not a block list to append to; add it by hand"
            ));
            continue;
        };

        let mut next_rules = rules.clone();
        next_rules.push(built.clone());
        let mut next = trial.clone();
        next.files.insert(path.clone(), after.into_bytes());
        match RepositoryPolicy::parse(&next, server) {
            Ok(p) if p.rules == next_rules && p.effects == current.effects => {
                trial = next;
                rules = next_rules;
                accepted_clusters.insert(cluster.id.clone());
                record_accepted(&mut out, cluster, &built, cited, &current.rules, history);
            }
            Ok(_) => out.rejected.push(format!(
                "{what}: {path} does not end with its `rules:` list; add it by hand"
            )),
            Err(errors) => {
                let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
                out.rejected.push(format!("{what}: {}", errors.join("; ")));
            }
        }
    }

    let path = &policy.rules_file;
    let (before, after) = (text(files, path), text(&trial, path));
    if before != after {
        out.files.push(Appended {
            path: path.clone(),
            before,
            after,
        });
    }

    out
}
