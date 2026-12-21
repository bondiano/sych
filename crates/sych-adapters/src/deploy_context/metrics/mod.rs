//! Metric-change extraction from diff hunks (`DIFF_BASE` vs `HEAD`) and bounded, per-rule
//! observability contract matching (`PrometheusRule`, Prometheus rules YAML, Grafana JSON
//! dashboards, OpenSLO/Sloth, Terraform alarms). Unrelated services in shared alert files are
//! never included in the sliced span.

mod slice;

use std::collections::BTreeSet;

use sych_core::deploy_context::{
    AlertReference, ArtifactRevision, AttachedArtifact, ContextCategory, MetricChange,
};
use sych_core::{CodeRef, PathClass, RepoPath, SourceSide, classify, glob_match, line_range};

use super::RetrievalBounds;
use super::manifests::{has_ext, is_denied_secret_infra_path};
use super::mapping::{ResolvedService, path_in_dir, path_matches_tokens, token_matches_identifier};
use crate::git::LocalSnapshot;
use slice::{
    contains_metric_identifier, extract_metrics_from_slice, find_metric_lines, pair_renamed_metric,
    slice_observability_rule,
};

const TF_ALARM_RESOURCES: &[&str] = &[
    "aws_cloudwatch_metric_alarm",
    "datadog_monitor",
    "grafana_rule_group",
    "google_monitoring_alert_policy",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ObsFormat {
    PrometheusYaml,
    GrafanaJson,
    TerraformAlarm,
    SloYaml,
}

impl ObsFormat {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::PrometheusYaml => "prometheus alert",
            Self::GrafanaJson => "grafana dashboard",
            Self::TerraformAlarm => "terraform alarm",
            Self::SloYaml => "slo contract",
        }
    }
}

pub(crate) struct ObsFile {
    pub(crate) path: RepoPath,
    pub(crate) format: ObsFormat,
}

pub(crate) struct MetricLookupOutcome {
    pub(crate) metric_changes: Vec<MetricChange>,
    pub(crate) alert_references: Vec<AlertReference>,
    pub(crate) limitations: Vec<String>,
}

/// Classifies non-secret observability / alert / dashboard / SLO files on `HEAD`.
pub(crate) fn classify_observability_files(
    snapshot: &LocalSnapshot,
    all_paths: &[RepoPath],
) -> Vec<ObsFile> {
    let mut out = Vec::new();
    for path in all_paths {
        let s = path.as_str();
        if is_denied_secret_infra_path(s) || classify(s, false) == PathClass::Test {
            continue;
        }

        let lower = s.to_ascii_lowercase();
        if has_ext(&lower, "yaml") || has_ext(&lower, "yml") {
            let Ok((_, text)) = snapshot.blob(SourceSide::Head, path) else {
                continue;
            };
            if text.contains("kind: PrometheusRule")
                || (text.contains("groups:")
                    && text.contains("rules:")
                    && (text.contains("alert:")
                        || text.contains("record:")
                        || text.contains("expr:")))
            {
                out.push(ObsFile {
                    path: path.clone(),
                    format: ObsFormat::PrometheusYaml,
                });
            } else if text.contains("kind: SLO")
                || (text.contains("sli:") && text.contains("objective:"))
            {
                out.push(ObsFile {
                    path: path.clone(),
                    format: ObsFormat::SloYaml,
                });
            }
        } else if has_ext(&lower, "json") {
            let path_hints = lower.contains("grafana")
                || lower.contains("dashboard")
                || lower.contains("alert")
                || lower.contains("monitor")
                || lower.contains("observability")
                || lower.contains("datadog");
            if !path_hints {
                continue;
            }

            let Ok((_, text)) = snapshot.blob(SourceSide::Head, path) else {
                continue;
            };
            if (text.contains("\"panels\"")
                && (text.contains("\"expr\"") || text.contains("\"targets\"")))
                || text.contains("\"alertRule\"")
                || text.contains("\"query\"")
            {
                out.push(ObsFile {
                    path: path.clone(),
                    format: ObsFormat::GrafanaJson,
                });
            }
        } else if has_ext(&lower, "tf") {
            let Ok((_, text)) = snapshot.blob(SourceSide::Head, path) else {
                continue;
            };
            if TF_ALARM_RESOURCES.iter().any(|r| text.contains(r)) {
                out.push(ObsFile {
                    path: path.clone(),
                    format: ObsFormat::TerraformAlarm,
                });
            }
        }
    }
    out
}

/// Extracts removed or renamed metrics from changed production hunks (`DIFF_BASE` vs `HEAD`) and
/// finds exact per-rule references in classified observability files on `HEAD`.
pub(crate) fn extract_and_match_metrics(
    snapshot: &LocalSnapshot,
    obs_files: &[ObsFile],
    fixture_paths: &[String],
    max_queries: usize,
    max_span_lines: u32,
) -> MetricLookupOutcome {
    let (metric_changes, truncated_queries) =
        extract_metric_changes(snapshot, obs_files, fixture_paths, max_queries);
    let alert_references =
        match_alert_references(snapshot, &metric_changes, obs_files, max_span_lines);

    let mut limitations = Vec::new();
    if truncated_queries > 0 {
        limitations.push(format!(
            "TRUNCATED: {truncated_queries} additional changed metric(s) omitted by \
             deploy_context.max_metric_queries ({max_queries})"
        ));
    }

    MetricLookupOutcome {
        metric_changes,
        alert_references,
        limitations,
    }
}

fn extract_metric_changes(
    snapshot: &LocalSnapshot,
    obs_files: &[ObsFile],
    fixture_paths: &[String],
    max_queries: usize,
) -> (Vec<MetricChange>, usize) {
    let obs_paths: BTreeSet<&RepoPath> = obs_files.iter().map(|f| &f.path).collect();
    let mut metric_changes = Vec::new();
    let mut seen_old: BTreeSet<(RepoPath, String)> = BTreeSet::new();
    let mut truncated_queries = 0_usize;

    for file in &snapshot.manifest.files {
        if file.hidden() {
            continue;
        }

        let Some(old) = &file.old else {
            continue;
        };
        let target_path = file.new.as_ref().map_or(&old.path, |s| &s.path);
        if obs_paths.contains(target_path)
            || classify(target_path.as_str(), false) == PathClass::Test
            || fixture_paths
                .iter()
                .any(|g| glob_match(g, target_path.as_str()))
            || is_denied_secret_infra_path(target_path.as_str())
        {
            continue;
        }

        let Ok((_, base_text)) = snapshot.blob(SourceSide::DiffBase, &old.path) else {
            continue;
        };
        let head_text = file
            .new
            .as_ref()
            .and_then(|new| snapshot.blob(SourceSide::Head, &new.path).ok())
            .map(|(_, t)| t)
            .unwrap_or_default();

        for hunk in &file.hunks {
            if hunk.old_lines == 0 {
                continue;
            }

            let base_end = hunk
                .old_start
                .saturating_add(hunk.old_lines)
                .saturating_sub(1);
            let base_slice = line_range(&base_text, hunk.old_start, base_end).unwrap_or_default();
            let base_hits = extract_metrics_from_slice(base_slice, hunk.old_start);
            if base_hits.is_empty() {
                continue;
            }

            let head_hits = if hunk.new_lines > 0 && !head_text.is_empty() {
                let head_end = hunk
                    .new_start
                    .saturating_add(hunk.new_lines)
                    .saturating_sub(1);
                let head_slice =
                    line_range(&head_text, hunk.new_start, head_end).unwrap_or_default();
                extract_metrics_from_slice(head_slice, hunk.new_start)
            } else {
                Vec::new()
            };
            let head_names: BTreeSet<&str> = head_hits.iter().map(|(n, _)| n.as_str()).collect();
            let base_names: BTreeSet<&str> = base_hits.iter().map(|(n, _)| n.as_str()).collect();
            let added: Vec<(&str, u32)> = head_hits
                .iter()
                .filter(|(n, _)| !base_names.contains(n.as_str()))
                .map(|(n, line)| (n.as_str(), *line))
                .collect();

            for (old_name, old_line) in &base_hits {
                if head_names.contains(old_name.as_str())
                    || (!head_text.is_empty() && contains_metric_identifier(&head_text, old_name))
                    || !seen_old.insert((target_path.clone(), old_name.clone()))
                {
                    continue;
                }

                if metric_changes.len() >= max_queries {
                    truncated_queries += 1;
                    continue;
                }

                let paired = pair_renamed_metric(old_name, &added);
                let base_ref = snapshot
                    .code_ref(SourceSide::DiffBase, &old.path, *old_line, *old_line)
                    .ok();
                let head_ref = paired.and_then(|(_, line)| {
                    file.new.as_ref().and_then(|new| {
                        snapshot
                            .code_ref(SourceSide::Head, &new.path, line, line)
                            .ok()
                    })
                });
                metric_changes.push(MetricChange {
                    old_name: old_name.clone(),
                    new_name: paired.map(|(n, _)| n.to_owned()),
                    source_path: target_path.clone(),
                    base_ref,
                    head_ref,
                });
            }
        }
    }

    (metric_changes, truncated_queries)
}

fn match_alert_references(
    snapshot: &LocalSnapshot,
    metric_changes: &[MetricChange],
    obs_files: &[ObsFile],
    max_span_lines: u32,
) -> Vec<AlertReference> {
    let mut alert_references = Vec::new();
    let head_oid = snapshot.snapshot.head.clone();
    let changed_head_paths: BTreeSet<&RepoPath> = snapshot
        .manifest
        .files
        .iter()
        .filter_map(|f| f.new.as_ref().map(|s| &s.path))
        .collect();

    for change in metric_changes {
        for obs in obs_files {
            let Ok((_, text)) = snapshot.blob(SourceSide::Head, &obs.path) else {
                continue;
            };
            let hit_lines = find_metric_lines(&text, &change.old_name);
            if hit_lines.is_empty() {
                continue;
            }

            let updated_in_change = changed_head_paths.contains(&obs.path)
                && change
                    .new_name
                    .as_deref()
                    .is_some_and(|new| contains_metric_identifier(&text, new));

            let mut seen_ranges: BTreeSet<(u32, u32)> = BTreeSet::new();
            for line in hit_lines {
                let (start, end, alert_name) =
                    slice_observability_rule(&text, obs.format, line, max_span_lines);
                if !seen_ranges.insert((start, end)) {
                    continue;
                }

                let Ok(code_ref) = snapshot.code_ref(SourceSide::Head, &obs.path, start, end)
                else {
                    continue;
                };
                alert_references.push(AlertReference {
                    metric_name: change.old_name.clone(),
                    renamed_to: change.new_name.clone(),
                    alert_name,
                    source_path: change.source_path.clone(),
                    path: obs.path.clone(),
                    code_ref,
                    revision_oid: head_oid.clone(),
                    updated_in_change,
                    format: obs.format.label().to_owned(),
                });
            }
        }
    }

    alert_references
}

/// Attaches colocated or explicitly configured observability files for a service (excluding
/// unrelated services' rules when slicing shared files).
pub(crate) fn collect_service_observability(
    snapshot: &LocalSnapshot,
    svc: &ResolvedService,
    obs_files: &[ObsFile],
    already_attached_alerts: &[AlertReference],
    bounds: RetrievalBounds,
    out: &mut Vec<AttachedArtifact>,
) {
    let head_oid = &snapshot.snapshot.head;
    let colocated = |p: &RepoPath| {
        svc.package_dirs
            .iter()
            .any(|d| !d.is_empty() && path_in_dir(p.as_str(), d))
    };
    let explicit_obs = |p: &RepoPath| {
        svc.explicit
            .as_ref()
            .is_some_and(|e| e.observability.iter().any(|g| glob_match(g, p.as_str())))
    };
    let has_explicit_obs = svc
        .explicit
        .as_ref()
        .is_some_and(|e| !e.observability.is_empty());

    for obs in obs_files {
        if out.len() >= bounds.spans {
            break;
        }

        if already_attached_alerts.iter().any(|a| a.path == obs.path) {
            continue;
        }

        let belongs = if has_explicit_obs {
            explicit_obs(&obs.path)
        } else {
            colocated(&obs.path) || path_matches_tokens(obs.path.as_str(), &svc.tokens)
        };
        if !belongs {
            continue;
        }

        let Ok((blob_oid, text)) = snapshot.blob(SourceSide::Head, &obs.path) else {
            continue;
        };
        let is_owned_file = has_explicit_obs || colocated(&obs.path);
        let code_ref: Option<CodeRef> = if is_owned_file {
            let total = u32::try_from(text.lines().count())
                .unwrap_or(u32::MAX)
                .max(1);
            let end = total.min(bounds.span_lines);
            snapshot.code_ref(SourceSide::Head, &obs.path, 1, end).ok()
        } else {
            // Shared observability files matched only by path token must slice to the rule,
            // panel or alarm resource mentioning this service so adjacent services stay excluded.
            let hit_line = text.lines().enumerate().find_map(|(i, line)| {
                svc.tokens
                    .iter()
                    .any(|tok| token_matches_identifier(line, tok))
                    .then(|| u32::try_from(i + 1).unwrap_or(u32::MAX))
            });
            hit_line.and_then(|line| {
                let (start, end, _) =
                    slice_observability_rule(&text, obs.format, line, bounds.span_lines);
                snapshot
                    .code_ref(SourceSide::Head, &obs.path, start, end)
                    .ok()
            })
        };
        if code_ref.is_none() && !is_owned_file {
            continue;
        }

        out.push(AttachedArtifact {
            category: ContextCategory::ObservabilityContract,
            path: obs.path.clone(),
            revision: ArtifactRevision {
                side: SourceSide::Head,
                commit_oid: head_oid.clone(),
                blob_oid: Some(blob_oid),
            },
            code_ref,
            summary: format!("{} in {}", obs.format.label(), obs.path),
            omitted_secrets: Vec::new(),
        });
    }
}
