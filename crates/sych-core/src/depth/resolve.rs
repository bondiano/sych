//! Branch normalization, deterministic change-class detection, and depth-plan resolution.

use std::collections::BTreeSet;

use super::{
    ChangeClass, EscalationRule, PATH_RISK_TABLE, ReviewDepthMode, ReviewDepthSettings,
    ReviewRouting, RoutingBudget,
};
use crate::config::{Budget, RepositoryPolicy, RuleKind, RuleSeverity};
use crate::{
    DiffManifest, FileChange, PathClass, RepoPath, SourceSide, SyntaxFacts, SyntaxKind, classify,
    glob_match,
};

/// Normalizes a Git ref string to a branch name suitable for branch-rule matching.
///
/// Strips `refs/heads/` and `refs/remotes/<remote>/`, ignores tags, `HEAD`, and raw SHA-1/SHA-256
/// object IDs.
#[must_use]
pub fn normalize_branch_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "HEAD" || is_hex_oid(trimmed) {
        return None;
    }

    if trimmed.starts_with("refs/tags/") {
        return None;
    }

    if let Some(branch) = trimmed.strip_prefix("refs/heads/") {
        return (!branch.is_empty()).then(|| branch.to_owned());
    }

    if let Some(remote_and_branch) = trimmed.strip_prefix("refs/remotes/") {
        let (_, branch) = remote_and_branch.split_once('/')?;
        return (!branch.is_empty() && branch != "HEAD").then(|| branch.to_owned());
    }

    if trimmed.starts_with("refs/") {
        return None;
    }

    Some(trimmed.to_owned())
}

fn is_hex_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn file_paths(file: &FileChange) -> impl Iterator<Item = &str> {
    file.old
        .iter()
        .chain(file.new.iter())
        .map(|s| s.path.as_str())
}

/// Deterministically detects change-risk classes from the diff manifest, syntax facts, security
/// scan result and accepted repository policy.
#[must_use]
pub fn detect_change_classes(
    manifest: &DiffManifest,
    syntax: &[SyntaxFacts],
    policy: &RepositoryPolicy,
    security_hits: bool,
) -> Vec<ChangeClass> {
    let mut classes = BTreeSet::new();
    if security_hits {
        classes.insert(ChangeClass::Security);
    }

    let effect_impl_paths: Vec<&str> = policy
        .effects
        .iter()
        .flat_map(|e| e.implementation_refs.iter().map(RepoPath::as_str))
        .collect();
    let high_risk_rule_globs: Vec<&[String]> = policy
        .rules
        .iter()
        .filter(|r| {
            r.kind == RuleKind::Invariant
                && r.required
                && matches!(
                    r.severity_on_violation,
                    Some(RuleSeverity::High | RuleSeverity::Critical)
                )
        })
        .map(|r| r.applies_to.paths.as_slice())
        .collect();

    for file in &manifest.files {
        if file.limitations.iter().any(|l| l == "SECRET_PATH") {
            classes.insert(ChangeClass::Security);
        }

        for path in file_paths(file) {
            for (globs, _, _, class) in PATH_RISK_TABLE {
                if globs.iter().any(|g| glob_match(g, path)) {
                    classes.insert(*class);
                }
            }

            if matches!(
                classify(path, file.generated),
                PathClass::Config | PathClass::Build
            ) {
                classes.insert(ChangeClass::DependencyOrBuild);
            }

            if effect_impl_paths.contains(&path) {
                classes.insert(ChangeClass::SideEffects);
            }

            if high_risk_rule_globs
                .iter()
                .any(|globs| globs.is_empty() || globs.iter().any(|g| glob_match(g, path)))
            {
                classes.insert(ChangeClass::HighRiskRule);
            }
        }
    }

    let changed_prod: BTreeSet<&str> = manifest
        .files
        .iter()
        .filter_map(|f| f.new.as_ref().map(|s| (s.path.as_str(), f.generated)))
        .filter(|(p, generated)| classify(p, *generated) == PathClass::Production)
        .map(|(p, _)| p)
        .collect();
    let has_error_trigger = syntax
        .iter()
        .filter(|s| s.side == SourceSide::Head)
        .flat_map(|s| &s.facts)
        .any(|f| {
            f.in_change
                && matches!(
                    f.kind,
                    SyntaxKind::ErrorFallback
                        | SyntaxKind::SwallowedException
                        | SyntaxKind::DiscardedResult
                )
                && changed_prod.contains(f.code_ref.path.as_str())
        });
    if has_error_trigger {
        classes.insert(ChangeClass::ErrorHandling);
    }

    classes.into_iter().collect()
}

/// Inputs for deterministic initial depth routing (before budget pre-flight & execution checks).
pub struct DepthInput<'a> {
    pub settings: &'a ReviewDepthSettings,
    pub server_budget: &'a Budget,
    pub target_ref: Option<&'a str>,
    pub head_ref: Option<&'a str>,
    pub manifest: &'a DiffManifest,
    pub change_classes: &'a [ChangeClass],
    /// Explicit local CLI `--depth` override.
    pub explicit_depth: Option<ReviewDepthMode>,
    /// Server manual `/sych deep` or `POST /v1/reviews { profile: "deep" }`.
    pub manual_deep: bool,
    /// Explicit CLI budget override (`--max-cost-micro-usd`, `--max-attempts`).
    pub budget_override: Option<&'a RoutingBudget>,
}

/// Resolved initial depth plan prior to runtime availability and tenant-spend checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepthPlan {
    pub routing: ReviewRouting,
    pub effective_budget: Budget,
}

fn changed_line_count(manifest: &DiffManifest) -> u32 {
    manifest.files.iter().fold(0u32, |acc, f| {
        if f.hunks.is_empty() {
            let fallback = f
                .new
                .as_ref()
                .and_then(|s| s.line_count)
                .or_else(|| f.old.as_ref().and_then(|s| s.line_count))
                .unwrap_or(0);
            acc.saturating_add(fallback)
        } else {
            f.hunks.iter().fold(acc, |sum, h| {
                sum.saturating_add(h.old_lines).saturating_add(h.new_lines)
            })
        }
    })
}

fn escalation_triggers(
    rule: &EscalationRule,
    manifest: &DiffManifest,
    change_classes: &[ChangeClass],
) -> Vec<String> {
    let mut triggers = Vec::new();
    for &class in &rule.change_classes {
        if change_classes.contains(&class) {
            triggers.push(class.as_str().to_owned());
        }
    }
    if !rule.paths.is_empty() {
        let matched = manifest
            .files
            .iter()
            .any(|f| file_paths(f).any(|p| rule.paths.iter().any(|g| glob_match(g, p))));
        if matched {
            triggers.push(format!("paths {:?}", rule.paths));
        }
    }

    if let Some(min_files) = rule.min_changed_files {
        let count = u32::try_from(manifest.files.len()).unwrap_or(u32::MAX);
        if count >= min_files {
            triggers.push(format!("{count} changed files (>= {min_files})"));
        }
    }

    if let Some(min_lines) = rule.min_changed_lines {
        let count = changed_line_count(manifest);
        if count >= min_lines {
            triggers.push(format!("{count} changed lines (>= {min_lines})"));
        }
    }

    triggers
}

/// Computes the deterministic initial depth plan, or `None` when depth routing is inactive
/// (neither `review_depth` policy nor explicit depth/budget flags are configured).
#[must_use]
pub fn resolve_depth(input: &DepthInput<'_>) -> Option<DepthPlan> {
    let settings = input.settings;
    let active = !settings.is_default()
        || input.explicit_depth.is_some()
        || input.budget_override.is_some_and(|b| !b.is_unset());
    if !active {
        return None;
    }

    let target_branch = input.target_ref.and_then(normalize_branch_name);
    let head_branch = input.head_ref.and_then(normalize_branch_name);

    let (mut mode, matched_branch_rule, branch_budget, mut reason_parts) =
        if let Some(explicit) = input.explicit_depth {
            (
                explicit,
                None,
                None,
                vec![format!("explicit --depth {explicit} override")],
            )
        } else if input.manual_deep {
            (
                ReviewDepthMode::DeepVerification,
                None,
                None,
                vec!["manual deep review request".to_owned()],
            )
        } else if let Some((rule, matched)) = settings.branches.iter().find_map(|rule| {
            rule.matches(target_branch.as_deref(), head_branch.as_deref())
                .map(|m| (rule, m))
        }) {
            let reason = rule
                .reason
                .clone()
                .unwrap_or_else(|| format!("branch rule `{matched}` defaults to {}", rule.mode));
            (rule.mode, Some(matched), rule.budget, vec![reason])
        } else {
            let default_mode = settings.default_mode.unwrap_or(ReviewDepthMode::Standard);
            let branch_note = match target_branch.as_deref() {
                Some(b) => format!("branch `{b}` matched default_mode `{default_mode}`"),
                None => format!("default_mode `{default_mode}`"),
            };
            (default_mode, None, None, vec![branch_note])
        };

    // Escalation only applies when not pinned to an explicit CLI `--depth` override, and only
    // raises the depth monotonically.
    let mut escalated = false;
    let mut escalation_budget: Option<RoutingBudget> = None;
    if input.explicit_depth.is_none() {
        let base_mode = mode;
        for rule in &settings.escalate {
            let triggers = escalation_triggers(rule, input.manifest, input.change_classes);
            if !triggers.is_empty() && rule.to > mode {
                mode = rule.to;
                escalated = mode > base_mode;
                escalation_budget = rule.budget;
                let note = rule.reason.as_deref().map_or_else(
                    || format!("escalated to {mode} for {}", triggers.join(", ")),
                    |r| format!("escalated to {mode} ({r}: {})", triggers.join(", ")),
                );
                reason_parts.push(note);
            }
        }
    }

    // Budget precedence:
    //   mode budget -> branch budget (unless escalated) -> escalation budget
    //   -> tightened by global review_depth.budget -> tightened by CLI override
    //   -> tightened strictly inside server budgets.analysis.
    let mut chosen = settings.budgets.for_mode(mode).copied().unwrap_or_default();
    if !escalated && let Some(b) = branch_budget {
        chosen = chosen.with_override(&b);
    }

    if escalated && let Some(b) = escalation_budget {
        chosen = chosen.with_override(&b);
    }

    if let Some(global) = &settings.budget {
        chosen = chosen.tighten(global);
    }

    if let Some(cli) = input.budget_override {
        chosen = chosen.tighten(cli);
    }

    let effective_budget = chosen.tighten_server(input.server_budget);
    let routing = ReviewRouting {
        selected_mode: mode,
        requested_mode: None,
        reason: reason_parts.join("; "),
        target_branch,
        head_branch,
        matched_branch_rule,
        matched_change_classes: input.change_classes.to_vec(),
        escalated,
        budget_exhausted: false,
        verification_fallback: false,
        effective_budget: Some(RoutingBudget::from_budget(&effective_budget)),
        skipped_checks: Vec::new(),
    };
    Some(DepthPlan {
        routing,
        effective_budget,
    })
}
