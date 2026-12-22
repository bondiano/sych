//! Bounded deployment, permission and observability context summary block for discovery and
//! verification prompts. Contains only allowlisted structure, revision identifiers and explicit
//! missing-context notes — never secret values or unrelated services.

use std::fmt::Write;

use super::context::Context;
use crate::deploy_context::{
    AlertReference, AnalyzerSummary, DeployContextFacts, DeploymentSummary, MappingSource,
    MetricChange, PermissionSummary, ServiceContext,
};
use crate::model::DataBlock;
use crate::{BackendStatus, RepoPath};

/// Adds a structured, secret-free deployment and observability summary DATA block and registers
/// its derived `EvidenceKind::Infrastructure` id when any service, metric/alert reference or
/// unmapped package applies to `unit_paths`.
pub fn add_deploy_context(
    context: &mut Context,
    facts: &DeployContextFacts,
    unit_paths: &[RepoPath],
) {
    let services: Vec<&ServiceContext> = facts
        .services
        .iter()
        .filter(|s| unit_paths.is_empty() || unit_paths.iter().any(|p| s.touches(p)))
        .collect();
    let alerts: Vec<_> = facts
        .alert_references
        .iter()
        .filter(|a| unit_paths.is_empty() || unit_paths.contains(&a.source_path))
        .collect();
    let metric_changes: Vec<_> = facts
        .metric_changes
        .iter()
        .filter(|m| unit_paths.is_empty() || unit_paths.contains(&m.source_path))
        .collect();
    let unmapped: Vec<&String> = facts
        .unmapped_packages
        .iter()
        .filter(|pkg| {
            unit_paths.is_empty()
                || unit_paths.iter().any(|p| {
                    p.as_str() == pkg.as_str()
                        || p.as_str()
                            .strip_prefix(pkg.as_str())
                            .is_some_and(|rest| rest.starts_with('/'))
                })
        })
        .collect();

    if services.is_empty()
        && alerts.is_empty()
        && metric_changes.is_empty()
        && unmapped.is_empty()
        && facts.imported_infra.is_empty()
    {
        return;
    }

    let head = DeployContextFacts::short_oid(&facts.head_oid);
    let base = DeployContextFacts::short_oid(&facts.diff_base_oid);
    let target = DeployContextFacts::short_oid(&facts.target_tip_oid);
    context.cite_contract(
        facts.evidence_id(),
        &format!(
            "deployment, permission and observability context (HEAD {head}, BASE {base}, \
             TARGET_TIP {target}; partial)"
        ),
    );

    let mut out = String::new();
    let _ = writeln!(
        out,
        "revisions: HEAD={head} DIFF_BASE={base} TARGET_TIP={target}"
    );

    for svc in &services {
        render_service(&mut out, svc);
    }

    if !metric_changes.is_empty() {
        render_metric_changes(&mut out, &metric_changes);
    }

    if !alerts.is_empty() {
        render_alerts(&mut out, &alerts);
    }

    if !facts.analyzers.is_empty() {
        render_analyzers(&mut out, &facts.analyzers);
    }

    render_list(
        &mut out,
        "imported CI infrastructure artifacts",
        &facts.imported_infra,
    );
    render_list(
        &mut out,
        "unmapped packages",
        &unmapped.iter().map(|s| (*s).clone()).collect::<Vec<_>>(),
    );
    render_list(
        &mut out,
        "missing context and limitations",
        &facts.limitations,
    );

    context.blocks.push(DataBlock {
        label: format!(
            "deployment and observability context (HEAD {head}; allowlisted structure only, \
             unrelated services and secret values excluded)"
        ),
        content: out,
    });
}

fn render_metric_changes(out: &mut String, changes: &[&MetricChange]) {
    out.push_str("changed/removed metrics:\n");
    for m in changes {
        match &m.new_name {
            Some(new) => {
                let _ = writeln!(out, "  - `{}` -> `{new}` in {}", m.old_name, m.source_path);
            }
            None => {
                let _ = writeln!(out, "  - `{}` removed in {}", m.old_name, m.source_path);
            }
        }
    }
}

fn render_alerts(out: &mut String, alerts: &[&AlertReference]) {
    out.push_str("matching alert / observability contracts:\n");
    for a in alerts {
        let state = if a.updated_in_change {
            "UPDATED in this change"
        } else {
            "UNCHANGED on HEAD"
        };
        let name = a.alert_name.as_deref().unwrap_or("-");
        let rev = DeployContextFacts::short_oid(&a.revision_oid);
        let blob = DeployContextFacts::short_oid(&a.code_ref.blob_oid);
        let rename = a
            .renamed_to
            .as_deref()
            .map_or_else(String::new, |n| format!(" (renamed to `{n}`)"));
        let _ = writeln!(
            out,
            "  - [{state}] {} `{name}` in {}:{}-{} (HEAD {rev}, blob {blob}): references \
             `{}`{rename}",
            a.format, a.path, a.code_ref.start_line, a.code_ref.end_line, a.metric_name,
        );
    }
}

fn render_analyzers(out: &mut String, analyzers: &[AnalyzerSummary]) {
    out.push_str("pinned infrastructure analyzers (#246):\n");
    for a in analyzers {
        let status = match a.status {
            BackendStatus::Ready => "READY",
            BackendStatus::Unsupported => "UNSUPPORTED",
            BackendStatus::Failed => "FAILED",
        };
        let _ = writeln!(
            out,
            "  - {} [{status}]: files={} validated_resources={} diagnostics={}",
            a.tool,
            a.files.len(),
            a.validated_resources,
            a.diagnostics_count
        );
        for lim in &a.limitations {
            let _ = writeln!(out, "    limitation: {lim}");
        }
    }
}

fn render_list(out: &mut String, title: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }

    let _ = writeln!(out, "{title}:");
    for item in items {
        let _ = writeln!(out, "  - {item}");
    }
}

fn mapping_label(source: MappingSource) -> &'static str {
    match source {
        MappingSource::ExplicitPolicy => "explicit .sych/config.yaml",
        MappingSource::PackageManifest => "package manifest",
        MappingSource::WorkspaceDependency => "workspace dependency graph",
        MappingSource::DirectoryConvention => "directory convention",
        MappingSource::MetricContractLookup => "metric contract lookup",
    }
}

fn render_service(out: &mut String, svc: &ServiceContext) {
    let _ = writeln!(
        out,
        "service `{}` (mapped via {}; changed: {}):",
        svc.name,
        mapping_label(svc.mapping_source),
        svc.matched_changed_paths
            .iter()
            .map(RepoPath::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    );
    for dep in &svc.deployment_summaries {
        render_deployment(out, dep);
    }
    for perm in &svc.permission_summaries {
        render_permission(out, perm);
    }
    for art in svc.all_artifacts() {
        if !art.omitted_secrets.is_empty() {
            let _ = writeln!(
                out,
                "  - secret omitted in {}: {}",
                art.path,
                art.omitted_secrets.join(", ")
            );
        }
    }
    for missing in &svc.missing_context {
        let _ = writeln!(out, "  - missing context: {missing}");
    }
}

fn render_deployment(out: &mut String, dep: &DeploymentSummary) {
    let ns = dep
        .namespace
        .as_deref()
        .map_or_else(String::new, |n| format!(" ns={n}"));
    let sa = dep
        .service_account
        .as_deref()
        .map_or_else(String::new, |s| format!(" serviceAccount={s}"));
    let ports = if dep.ports.is_empty() {
        String::new()
    } else {
        format!(
            " ports=[{}]",
            dep.ports
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    let env_names = if dep.env_names.is_empty() {
        String::new()
    } else {
        format!(" env_names=[{}]", dep.env_names.join(","))
    };
    let secrets = if dep.secret_refs.is_empty() {
        String::new()
    } else {
        format!(" secret_refs=[{}]", dep.secret_refs.join(","))
    };
    let templated = if dep.templated { " [TEMPLATED]" } else { "" };
    let rev = DeployContextFacts::short_oid(&dep.revision.commit_oid);
    let _ = writeln!(
        out,
        "  - deployment {} `{}` in {} ({:?} {rev}){ns}{sa}{ports}{env_names}{secrets}{templated}",
        dep.kind, dep.name, dep.path, dep.revision.side
    );
}

fn render_permission(out: &mut String, perm: &PermissionSummary) {
    let subj = perm
        .subject
        .as_deref()
        .map_or_else(String::new, |s| format!(" subject={s}"));
    let actions = if perm.actions.is_empty() {
        String::new()
    } else {
        format!(" actions=[{}]", perm.actions.join(","))
    };
    let resources = if perm.resources.is_empty() {
        String::new()
    } else {
        format!(" resources=[{}]", perm.resources.join(","))
    };
    let rev = DeployContextFacts::short_oid(&perm.revision.commit_oid);
    let _ = writeln!(
        out,
        "  - permission {} `{}` in {} ({:?} {rev}){subj}{actions}{resources}",
        perm.kind, perm.name, perm.path, perm.revision.side
    );
}
