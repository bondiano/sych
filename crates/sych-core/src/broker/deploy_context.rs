//! Bounded deployment, permission and observability context observations for `ContextBroker`.

use super::Priority;
use super::build::{Candidate, file_for};
use super::observations::push_gap;
use crate::deploy_context::{ContextCategory, DeployContextFacts};
use crate::{Completeness, DiffManifest, RepoPath};

/// Attaches bounded spans from `DeployContextFacts` for the current unit's file:
/// unchanged alerts referencing a removed or renamed metric refute; matched service manifests,
/// permission declarations and observability contracts support; explicit missing context and
/// revision limitations go to packet gaps.
pub(super) fn deploy_context(
    facts: &DeployContextFacts,
    path: &RepoPath,
    manifest: &DiffManifest,
    out: &mut Vec<Candidate>,
    gaps: &mut Vec<String>,
) {
    let Some(file) = file_for(manifest, path) else {
        return;
    };
    let names: Vec<&RepoPath> = file.old.iter().chain(&file.new).map(|s| &s.path).collect();
    let evidence = Some(facts.evidence_id());
    let mut matched = false;

    for alert in facts
        .alert_references
        .iter()
        .filter(|a| names.contains(&&a.source_path))
    {
        matched = true;
        let rev = DeployContextFacts::short_oid(&alert.revision_oid);
        let alert_label = alert.alert_name.as_deref().map_or_else(
            || alert.format.clone(),
            |n| format!("{} `{n}`", alert.format),
        );
        let (priority, reason) = if alert.updated_in_change {
            (
                Priority::Supporting,
                format!(
                    "observability contract {alert_label} (HEAD {rev}) updated alongside metric `{}`",
                    alert.metric_name
                ),
            )
        } else {
            let change = match &alert.renamed_to {
                Some(new) => format!("renamed metric `{}` -> `{new}`", alert.metric_name),
                None => format!("removed metric `{}`", alert.metric_name),
            };
            (
                Priority::Refuting,
                format!("unchanged {alert_label} (HEAD {rev}) still references {change}"),
            )
        };
        out.push(Candidate {
            side: alert.code_ref.side,
            path: alert.code_ref.path.clone(),
            start: alert.code_ref.start_line,
            end: alert.code_ref.end_line,
            priority,
            reason,
            evidence,
            completeness: Completeness::Partial,
            link: None,
        });
    }

    for service in facts
        .services
        .iter()
        .filter(|s| names.iter().any(|p| s.touches(p)))
    {
        matched = true;
        for artifact in service.all_artifacts() {
            let Some(code_ref) = &artifact.code_ref else {
                continue;
            };
            let kind = match artifact.category {
                ContextCategory::DeploymentManifest => "deployment manifest",
                ContextCategory::PermissionDeclaration => "permission declaration",
                ContextCategory::ObservabilityContract => "observability contract",
            };
            let rev = DeployContextFacts::short_oid(&artifact.revision.commit_oid);
            out.push(Candidate {
                side: code_ref.side,
                path: code_ref.path.clone(),
                start: code_ref.start_line,
                end: code_ref.end_line,
                priority: Priority::Supporting,
                reason: format!(
                    "service `{}` {kind} ({:?} {rev}): {}",
                    service.name, artifact.revision.side, artifact.summary
                ),
                evidence,
                completeness: Completeness::Partial,
                link: None,
            });
        }
        for missing in &service.missing_context {
            push_gap(gaps, missing.clone());
        }
    }

    if matched
        || facts.unmapped_packages.iter().any(|pkg| {
            names.iter().any(|p| {
                p.as_str() == pkg.as_str()
                    || p.as_str()
                        .strip_prefix(pkg.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            })
        })
    {
        for limitation in &facts.limitations {
            push_gap(gaps, limitation.clone());
        }
    }
}
