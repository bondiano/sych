//! Filtering, deduplication, deterministic topic/path grouping, conflict and rule-overlap
//! detection, and scope-coverage preview for human pull-request review comments.

use std::cmp::Reverse;
use std::collections::BTreeSet;

use crate::config::Rule;
use crate::glob_match;
use crate::publication::{count_shared, informative_tokens};
use crate::secrets::{is_secret_path, redact};
use crate::suggest::directory_glob;

use super::MAX_CLUSTERS;
use super::human_analysis::{detect_conflicts, rule_overlaps_existing};

/// One pull-request review comment fetched from a closed PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumanReviewComment {
    /// Provider comment id (positive).
    pub id: u64,
    /// Pull request number.
    pub pr_number: u64,
    /// Login of the PR author, used to exclude self-replies.
    pub pr_author: String,
    /// Login of the comment author.
    pub author: String,
    /// Whether the provider marked the author account as a bot.
    pub author_is_bot: bool,
    /// Repository-relative file path the comment is anchored to.
    pub path: String,
    /// Raw comment text.
    pub body: String,
    /// Parent review comment id when this comment is a reply in a thread.
    pub in_reply_to_id: Option<u64>,
    /// Canonical permalink to the comment on the host.
    pub permalink: String,
    /// Creation timestamp (unix seconds).
    pub created_at: i64,
}

/// One historical closed PR with its changed file paths, used for scope-coverage previews.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoricalChange {
    pub pr_number: u64,
    pub title: String,
    pub paths: Vec<String>,
}

/// Counts of raw review comments excluded before clustering.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilterStats {
    pub raw_comments: usize,
    pub duplicates: usize,
    pub sych_own: usize,
    pub bots: usize,
    pub pr_author_replies: usize,
    pub secret_paths: usize,
    pub non_actionable: usize,
    pub kept: usize,
}

/// Recurring human review guidance grouped by topic and path scope across independent PRs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumanCluster {
    /// `c1`, `c2`, … in the deterministic order sent to the model.
    pub id: String,
    /// Tightest directory glob covering the cluster (`dir/**`, or `*` for root files).
    pub glob: String,
    /// Informative topic words of the cluster's seed comment.
    pub words: BTreeSet<String>,
    /// Distinct file paths seen in this cluster.
    pub paths: BTreeSet<String>,
    /// Filtered comments belonging to this cluster, ordered by `(pr_number, id)`.
    pub comments: Vec<HumanReviewComment>,
    /// Count of independent pull requests in `comments`.
    pub distinct_prs: usize,
    /// Count of distinct human reviewers in `comments`.
    pub distinct_authors: usize,
}

/// Detected opposing directives between two human review comments on overlapping topics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictNotice {
    pub cluster_id: String,
    pub comment_a_id: u64,
    pub comment_a_pr: u64,
    pub comment_a_permalink: String,
    pub comment_b_id: u64,
    pub comment_b_pr: u64,
    pub comment_b_permalink: String,
    pub shared_terms: Vec<String>,
}

/// Detected overlap between a cluster or proposed rule and an existing rule in `.sych/rules.yaml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlapNotice {
    pub cluster_id: String,
    pub proposed_rule_id: Option<String>,
    pub existing_rule_id: String,
    pub existing_rule_title: String,
    pub shared_terms: Vec<String>,
}

/// Deterministic analysis of fetched human review comments before any model call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HumanClusterReport {
    pub stats: FilterStats,
    pub clusters: Vec<HumanCluster>,
    pub omitted_clusters: usize,
    pub conflicts: Vec<ConflictNotice>,
    pub overlaps: Vec<OverlapNotice>,
}

/// Scope-coverage preview of a proposed rule's path filters against historical closed PRs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopePreview {
    pub rule_id: String,
    pub cluster_id: String,
    pub paths: Vec<String>,
    pub supporting_permalinks: Vec<(u64, String)>,
    pub matched_prs: Vec<u64>,
    pub total_historical_prs: usize,
}

fn is_sych_comment(comment: &HumanReviewComment) -> bool {
    let lower_author = comment.author.trim().to_ascii_lowercase();
    comment.body.contains("<!-- sych:")
        || matches!(
            lower_author.as_str(),
            "sych" | "sych[bot]" | "sych-bot" | "sych-reviewer" | "sych-reviewer[bot]"
        )
}

fn is_bot_author(comment: &HumanReviewComment) -> bool {
    if comment.author_is_bot {
        return true;
    }

    let lower = comment.author.trim().to_ascii_lowercase();
    lower.ends_with("[bot]")
        || lower.ends_with("-bot")
        || matches!(
            lower.as_str(),
            "dependabot"
                | "renovate"
                | "github-actions"
                | "codecov"
                | "sonarcloud"
                | "coderabbitai"
                | "copilot"
        )
}

fn is_pr_author_reply(comment: &HumanReviewComment) -> bool {
    !comment.pr_author.is_empty() && comment.author.eq_ignore_ascii_case(&comment.pr_author)
}

/// Removes quoted reply lines (`> ...`), fenced code blocks, inline URLs, and `@mentions` so
/// chatter checks and topic extraction inspect only the reviewer's own prose.
pub(super) fn strip_non_prose(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut in_fence = false;
    for line in body.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }

        if in_fence || trimmed.starts_with('>') {
            continue;
        }

        for word in trimmed.split_whitespace() {
            if word.starts_with("http://") || word.starts_with("https://") || word.starts_with('@')
            {
                continue;
            }

            if !out.is_empty() {
                out.push(' ');
            }

            out.push_str(word);
        }
        out.push('\n');
    }
    out
}

fn normalize_for_dedup(body: &str) -> String {
    body.split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_single_chatter(clause: &str) -> bool {
    let cleaned: String = clause
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '+' || c == '-' || c.is_whitespace() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect();
    let normalized = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return true;
    }

    matches!(
        normalized.as_str(),
        "lgtm"
            | "looks good"
            | "looks good to me"
            | "ship it"
            | "shipit"
            | "+1"
            | "-1"
            | "+100"
            | "thumbs up"
            | "approved"
            | "approve"
            | "thanks"
            | "thank you"
            | "thx"
            | "ty"
            | "done"
            | "fixed"
            | "updated"
            | "addressed"
            | "resolved"
            | "good catch"
            | "nice catch"
            | "nice"
            | "great"
            | "awesome"
            | "sgtm"
            | "sg"
            | "ack"
            | "ok"
            | "okay"
            | "sure"
            | "makes sense"
            | "agreed"
            | "agree"
            | "nit"
            | "nitpick"
            | "ditto"
            | "same"
            | "same here"
            | "ptal"
            | "bump"
            | "ping"
            | "np"
            | "no problem"
            | "sounds good"
            | "works for me"
            | "wfm"
            | "will do"
            | "on it"
            | "fair enough"
            | "fair point"
            | "got it"
            | "cool"
            | "yep"
            | "yup"
            | "yes"
            | "no"
    )
}

fn is_chatter_phrase(prose: &str) -> bool {
    let trimmed = prose.trim();
    if trimmed.is_empty() {
        return true;
    }

    if trimmed
        .lines()
        .all(|line| line.trim_start().starts_with("/sych"))
    {
        return true;
    }

    trimmed
        .split([',', ';', '.', '!', '?', '\n'])
        .all(is_single_chatter)
}

/// Filler and polarity words excluded from topic tokens so opposing directives on the same topic
/// ("always retry connection errors" vs "never retry connection errors") group together and can
/// be flagged as a conflict.
fn is_topic_filler(word: &str) -> bool {
    matches!(
        word,
        "please"
            | "should"
            | "shouldn"
            | "shouldnt"
            | "could"
            | "would"
            | "must"
            | "mustn"
            | "mustnt"
            | "always"
            | "never"
            | "avoid"
            | "prefer"
            | "instead"
            | "forbid"
            | "forbidden"
            | "don"
            | "dont"
            | "doesn"
            | "doesnt"
            | "cannot"
            | "cant"
            | "here"
            | "there"
            | "also"
            | "just"
            | "really"
            | "make"
            | "sure"
            | "need"
            | "needs"
            | "let"
            | "lets"
            | "think"
            | "maybe"
            | "nit"
            | "nitpick"
            | "use"
            | "using"
            | "used"
            | "keep"
            | "code"
            | "file"
            | "line"
            | "change"
            | "changes"
            | "want"
            | "good"
            | "better"
            | "best"
            | "ensure"
            | "require"
            | "required"
            | "allow"
            | "allowed"
            | "stop"
            | "redacted"
    )
}

pub(super) fn topic_tokens(text: &str) -> BTreeSet<String> {
    let mut tokens = informative_tokens(text);
    tokens.retain(|w| !is_topic_filler(w));
    tokens
}

fn similar_topic(seed: &BTreeSet<String>, words: &BTreeSet<String>) -> bool {
    let shorter = seed.len().min(words.len());
    if shorter < 2 {
        return false;
    }

    let shared = count_shared(seed, words);
    shared >= 2 && shared * 5 >= shorter * 2
}

/// Combines two directory globs when they are equal or one is an ancestor of the other
/// (`src/db/**` + `src/db/queries/**` → `src/db/**`). Sibling directories stay separate.
pub(super) fn compatible_glob(a: &str, b: &str) -> Option<String> {
    if a == b {
        return Some(a.to_owned());
    }

    let dir_a = a.strip_suffix("/**")?;
    let dir_b = b.strip_suffix("/**")?;
    if dir_a.starts_with(dir_b) && dir_a.as_bytes().get(dir_b.len()) == Some(&b'/') {
        return Some(b.to_owned());
    }

    if dir_b.starts_with(dir_a) && dir_b.as_bytes().get(dir_a.len()) == Some(&b'/') {
        return Some(a.to_owned());
    }

    None
}

fn filter_comments(
    comments: &[HumanReviewComment],
) -> (FilterStats, Vec<(&HumanReviewComment, BTreeSet<String>)>) {
    let mut stats = FilterStats {
        raw_comments: comments.len(),
        ..FilterStats::default()
    };
    let mut ordered: Vec<&HumanReviewComment> = comments.iter().collect();
    ordered.sort_by_key(|c| (c.pr_number, c.id, c.created_at));

    let mut seen_ids = BTreeSet::new();
    let mut seen_deliveries = BTreeSet::new();
    let mut kept = Vec::new();

    for comment in ordered {
        let dedup_key = (
            comment.pr_number,
            comment.author.trim().to_ascii_lowercase(),
            comment.path.clone(),
            normalize_for_dedup(&comment.body),
        );
        if !seen_ids.insert(comment.id) || !seen_deliveries.insert(dedup_key) {
            stats.duplicates += 1;
            continue;
        }

        if is_sych_comment(comment) {
            stats.sych_own += 1;
            continue;
        }

        if is_bot_author(comment) {
            stats.bots += 1;
            continue;
        }

        if is_pr_author_reply(comment) {
            stats.pr_author_replies += 1;
            continue;
        }

        if is_secret_path(&comment.path) {
            stats.secret_paths += 1;
            continue;
        }

        let redacted_body = redact(&comment.body);
        let prose = strip_non_prose(&redacted_body);
        let words = topic_tokens(&prose);
        if is_chatter_phrase(&prose) || words.len() < 2 {
            stats.non_actionable += 1;
            continue;
        }

        stats.kept += 1;
        kept.push((comment, words));
    }

    (stats, kept)
}

fn group_comments(
    kept: Vec<(&HumanReviewComment, BTreeSet<String>)>,
    min_occurrences: usize,
) -> (Vec<HumanCluster>, usize) {
    let mut all: Vec<HumanCluster> = Vec::new();
    for (comment, words) in kept {
        let glob = directory_glob(&comment.path).unwrap_or_else(|| "*".into());
        let matched = all.iter_mut().find_map(|c| {
            let merged_glob = compatible_glob(&c.glob, &glob)?;
            similar_topic(&c.words, &words).then_some((c, merged_glob))
        });
        if let Some((c, merged_glob)) = matched {
            c.glob = merged_glob;
            c.paths.insert(comment.path.clone());
            c.comments.push(comment.clone());
        } else {
            let mut paths = BTreeSet::new();
            paths.insert(comment.path.clone());
            all.push(HumanCluster {
                id: String::new(),
                glob,
                words,
                paths,
                comments: vec![comment.clone()],
                distinct_prs: 0,
                distinct_authors: 0,
            });
        }
    }

    let threshold = min_occurrences.max(2);
    for c in &mut all {
        let prs: BTreeSet<u64> = c.comments.iter().map(|cm| cm.pr_number).collect();
        let authors: BTreeSet<String> = c
            .comments
            .iter()
            .map(|cm| cm.author.to_ascii_lowercase())
            .collect();
        c.distinct_prs = prs.len();
        c.distinct_authors = authors.len();
    }
    all.retain(|c| c.distinct_prs >= threshold);
    all.sort_by(|a, b| {
        let a_first = a.comments.first().map_or((0, 0), |c| (c.pr_number, c.id));
        let b_first = b.comments.first().map_or((0, 0), |c| (c.pr_number, c.id));
        (
            Reverse(a.distinct_prs),
            Reverse(a.comments.len()),
            &a.glob,
            a_first,
        )
            .cmp(&(
                Reverse(b.distinct_prs),
                Reverse(b.comments.len()),
                &b.glob,
                b_first,
            ))
    });

    let omitted_clusters = all.len().saturating_sub(MAX_CLUSTERS);
    all.truncate(MAX_CLUSTERS);
    for (i, c) in all.iter_mut().enumerate() {
        c.id = format!("c{}", i + 1);
    }
    (all, omitted_clusters)
}

/// Filters, deduplicates and deterministically groups fetched human review comments into recurring
/// clusters that span at least `min_occurrences` (at minimum 2) independent pull requests.
pub fn analyze_human_comments(
    comments: &[HumanReviewComment],
    existing_rules: &[Rule],
    min_occurrences: usize,
) -> HumanClusterReport {
    let (stats, kept) = filter_comments(comments);
    let (clusters, omitted_clusters) = group_comments(kept, min_occurrences);
    let conflicts = detect_conflicts(&clusters);
    let mut overlaps = Vec::new();
    for cluster in &clusters {
        let mut combined_tokens = cluster.words.clone();
        for comment in &cluster.comments {
            let redacted_body = redact(&comment.body);
            combined_tokens.extend(topic_tokens(&strip_non_prose(&redacted_body)));
        }
        overlaps.extend(rule_overlaps_existing(
            &cluster.id,
            None,
            &cluster.paths,
            &cluster.glob,
            &combined_tokens,
            existing_rules,
        ));
    }

    HumanClusterReport {
        stats,
        clusters,
        omitted_clusters,
        conflicts,
        overlaps,
    }
}

/// Computes which historical closed PRs would be selected by `rule`'s path filters. This measures
/// scope coverage only; actual violations require evaluating each change.
pub fn scope_preview(
    rule: &Rule,
    cluster_id: &str,
    supporting_permalinks: Vec<(u64, String)>,
    history: &[HistoricalChange],
) -> ScopePreview {
    let mut matched_prs: Vec<u64> = history
        .iter()
        .filter(|pr| {
            rule.applies_to.paths.is_empty()
                || pr.paths.iter().any(|path| {
                    rule.applies_to
                        .paths
                        .iter()
                        .any(|glob| glob_match(glob, path))
                })
        })
        .map(|pr| pr.pr_number)
        .collect();
    matched_prs.sort_unstable();
    matched_prs.dedup();
    ScopePreview {
        rule_id: rule.id.clone(),
        cluster_id: cluster_id.to_owned(),
        paths: rule.applies_to.paths.clone(),
        supporting_permalinks,
        matched_prs,
        total_historical_prs: history.len(),
    }
}
