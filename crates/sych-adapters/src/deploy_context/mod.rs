//! Bounded deployment, permission and observability context collector operating strictly on the
//! pinned Git snapshot (`HEAD`, `DIFF_BASE`, `TARGET_TIP`) and imported CI artifacts.

mod analyzers;
mod manifests;
mod mapping;
mod metrics;

use sych_core::deploy_context::{
    AlertReference, DeployContextFacts, DeployContextSettings, MetricChange, ServiceContext,
};
use sych_core::rule_checks::ScipProject;
use sych_core::{CiFacts, GitObjectId, LintFacts, RepoPath, SchemaVersion, SourceSide, glob_match};

use crate::git::LocalSnapshot;
use crate::semantic::Options;

/// Per-service retrieval bounds passed to manifest, permission and observability collectors.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RetrievalBounds {
    pub(crate) files: usize,
    pub(crate) spans: usize,
    pub(crate) span_lines: u32,
}

/// Collects bounded deployment manifests, permission declarations, and metric/alert contracts for
/// the services and metrics touched by `snapshot`. Returns `None` when disabled or when the
/// change touches no mappable service, no metric change, and no repository infra/observability
/// surface.
pub fn collect(
    snapshot: &LocalSnapshot,
    settings: &DeployContextSettings,
    scip_projects: &[ScipProject],
    existing_lint: &[LintFacts],
    ci: &[CiFacts],
    fixture_paths: &[String],
    analyzer_options: Option<&Options<'_>>,
) -> Option<DeployContextFacts> {
    if !settings.enabled || snapshot.snapshot.is_project() {
        return None;
    }

    let all_paths: Vec<RepoPath> = snapshot
        .list_paths(SourceSide::Head)
        .unwrap_or_default()
        .into_iter()
        .filter(|p| !fixture_paths.iter().any(|g| glob_match(g, p.as_str())))
        .collect();

    let obs_files = metrics::classify_observability_files(snapshot, &all_paths);
    let k8s = manifests::index_k8s(snapshot, &all_paths);
    let has_repo_infra_or_obs = !settings.services.is_empty()
        || !obs_files.is_empty()
        || !k8s.workloads.is_empty()
        || !k8s.templates.is_empty()
        || !k8s.roles.is_empty()
        || all_paths
            .iter()
            .any(|p| mapping::is_infra_or_obs_candidate_path(p.as_str()));

    let max_metric_queries = usize::try_from(settings.max_metric_queries).unwrap_or(usize::MAX);
    let metric_outcome = metrics::extract_and_match_metrics(
        snapshot,
        &obs_files,
        fixture_paths,
        max_metric_queries,
        settings.max_span_lines,
    );
    let (imported_infra, has_head_rendered_k8s) = analyzers::summarize_imported_infra(ci);
    if !has_repo_infra_or_obs
        && metric_outcome.metric_changes.is_empty()
        && imported_infra.is_empty()
    {
        return None;
    }

    let mapped = mapping::resolve_services(
        snapshot,
        settings,
        &all_paths,
        scip_projects,
        fixture_paths,
        has_repo_infra_or_obs,
    );
    let bounds = RetrievalBounds {
        files: usize::try_from(settings.max_files_per_service).unwrap_or(usize::MAX),
        spans: usize::try_from(settings.max_spans_per_category).unwrap_or(usize::MAX),
        span_lines: settings.max_span_lines,
    };

    let input = ServiceCollectionInput {
        k8s: &k8s,
        all_paths: &all_paths,
        obs_files: &obs_files,
        alert_references: &metric_outcome.alert_references,
        has_head_rendered_k8s,
        bounds,
    };
    let (services, mut attached_files) =
        collect_services_with_input(snapshot, mapped.services, &input);
    if services.is_empty()
        && metric_outcome.metric_changes.is_empty()
        && metric_outcome.alert_references.is_empty()
        && mapped.unmapped_packages.is_empty()
        && imported_infra.is_empty()
    {
        return None;
    }

    for alert in &metric_outcome.alert_references {
        if !attached_files.contains(&alert.path) {
            attached_files.push(alert.path.clone());
        }
    }

    let analyzer_summaries = if settings.run_analyzers {
        analyzers::run_analyzers(snapshot, analyzer_options, &attached_files, existing_lint)
    } else {
        Vec::new()
    };

    let head_oid = snapshot.snapshot.head.clone();
    let limitations = build_limitations(
        &head_oid,
        mapped.limitations,
        metric_outcome.limitations,
        &metric_outcome.metric_changes,
        &metric_outcome.alert_references,
    );

    Some(DeployContextFacts {
        schema_version: SchemaVersion,
        source_snapshot_id: snapshot.snapshot.id.clone(),
        head_oid,
        diff_base_oid: snapshot.snapshot.diff_base.clone(),
        target_tip_oid: snapshot.snapshot.target_tip.clone(),
        services,
        metric_changes: metric_outcome.metric_changes,
        alert_references: metric_outcome.alert_references,
        analyzers: analyzer_summaries,
        imported_infra,
        unmapped_packages: mapped.unmapped_packages,
        limitations,
    })
}

struct ServiceCollectionInput<'a> {
    k8s: &'a manifests::K8sIndex,
    all_paths: &'a [RepoPath],
    obs_files: &'a [metrics::ObsFile],
    alert_references: &'a [AlertReference],
    has_head_rendered_k8s: bool,
    bounds: RetrievalBounds,
}

fn collect_services_with_input(
    snapshot: &LocalSnapshot,
    resolved_services: Vec<mapping::ResolvedService>,
    input: &ServiceCollectionInput<'_>,
) -> (Vec<ServiceContext>, Vec<RepoPath>) {
    let head_oid = &snapshot.snapshot.head;
    let mut services = Vec::new();
    let mut attached_files: Vec<RepoPath> = Vec::new();

    for resolved in resolved_services {
        let mut infra = manifests::collect_service_infra(
            snapshot,
            &resolved,
            input.k8s,
            input.all_paths,
            input.has_head_rendered_k8s,
            input.bounds,
        );
        metrics::collect_service_observability(
            snapshot,
            &resolved,
            input.obs_files,
            input.alert_references,
            input.bounds,
            &mut infra.observability,
        );
        let has_service_alerts = input
            .alert_references
            .iter()
            .any(|a| resolved.changed_paths.contains(&a.source_path));
        if infra.observability.is_empty() && !has_service_alerts {
            let short_head = DeployContextFacts::short_oid(head_oid);
            infra.missing_context.push(format!(
                "MISSING_OBSERVABILITY_CONTRACTS: no alert rules, dashboards, ServiceMonitors or \
                 SLOs matched service `{}` in repository HEAD {short_head}",
                resolved.name
            ));
        }

        for p in infra.attached_files {
            if !attached_files.contains(&p) {
                attached_files.push(p);
            }
        }
        for art in &infra.observability {
            if !attached_files.contains(&art.path) {
                attached_files.push(art.path.clone());
            }
        }
        services.push(ServiceContext {
            name: resolved.name,
            mapping_source: resolved.source,
            matched_changed_paths: resolved.changed_paths,
            manifests: infra.manifests,
            permissions: infra.permissions,
            observability: infra.observability,
            deployment_summaries: infra.deployment_summaries,
            permission_summaries: infra.permission_summaries,
            missing_context: infra.missing_context,
        });
    }

    (services, attached_files)
}

fn build_limitations(
    head_oid: &GitObjectId,
    mut mapped: Vec<String>,
    metric_limits: Vec<String>,
    metric_changes: &[MetricChange],
    alert_references: &[AlertReference],
) -> Vec<String> {
    mapped.extend(metric_limits);
    if !metric_changes.is_empty() && alert_references.is_empty() {
        let names: Vec<&str> = metric_changes.iter().map(|m| m.old_name.as_str()).collect();
        mapped.push(format!(
            "MISSING_OBSERVABILITY_CONTRACTS: no in-repository alert rule or dashboard referenced \
             changed metric(s) [{}] at HEAD {}; external monitoring/dashboards outside this \
             repository are not observed",
            names.join(", "),
            DeployContextFacts::short_oid(head_oid)
        ));
    }

    mapped.push(format!(
        "REPOSITORY_SNAPSHOT_ONLY: deployment and observability context comes from pinned \
         HEAD {} (and imported CI artifacts when present); live cluster state and external \
         SaaS/GitOps alert rules outside this repository are not observed",
        DeployContextFacts::short_oid(head_oid)
    ));
    mapped
}
