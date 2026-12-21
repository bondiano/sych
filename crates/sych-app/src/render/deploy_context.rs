//! Deployment, permission and observability context section in a Markdown review report.

use std::fmt::Write;

use sych_core::deploy_context::{DeployContextFacts, MappingSource};

use super::{md, tag};

pub(super) fn deploy_context(out: &mut String, facts: Option<&DeployContextFacts>) {
    let Some(facts) = facts else {
        return;
    };

    out.push_str("\n## Deployment and observability context\n\n");
    let _ = writeln!(
        out,
        "- revisions: HEAD `{}`, DIFF_BASE `{}`, TARGET_TIP `{}`",
        DeployContextFacts::short_oid(&facts.head_oid),
        DeployContextFacts::short_oid(&facts.diff_base_oid),
        DeployContextFacts::short_oid(&facts.target_tip_oid),
    );

    for svc in &facts.services {
        let source = match svc.mapping_source {
            MappingSource::ExplicitPolicy => "explicit policy",
            MappingSource::PackageManifest => "package manifest",
            MappingSource::WorkspaceDependency => "workspace dependency",
            MappingSource::DirectoryConvention => "directory convention",
            MappingSource::MetricContractLookup => "metric contract lookup",
        };
        let changed: Vec<String> = svc
            .matched_changed_paths
            .iter()
            .map(|p| md(p.as_str()))
            .collect();
        let _ = writeln!(
            out,
            "- service `{}` ({source}): changed [{}]; {} manifest(s), {} permission(s), {} \
             observability item(s)",
            md(&svc.name),
            changed.join(", "),
            svc.manifests.len(),
            svc.permissions.len(),
            svc.observability.len(),
        );
        for missing in &svc.missing_context {
            let _ = writeln!(out, "  - missing context: {}", md(missing));
        }
    }

    for alert in &facts.alert_references {
        let state = if alert.updated_in_change {
            "updated"
        } else {
            "unchanged"
        };
        let renamed = alert
            .renamed_to
            .as_deref()
            .map_or_else(String::new, |n| format!(" -> `{}`", md(n)));
        let alert_name = alert.alert_name.as_deref().unwrap_or("-");
        let _ = writeln!(
            out,
            "- alert [{state}] {} `{}` in {}:{}-{} (HEAD `{}`): metric `{}`{renamed}",
            md(&alert.format),
            md(alert_name),
            md(alert.path.as_str()),
            alert.code_ref.start_line,
            alert.code_ref.end_line,
            DeployContextFacts::short_oid(&alert.revision_oid),
            md(&alert.metric_name),
        );
    }

    for analyzer in &facts.analyzers {
        let _ = writeln!(
            out,
            "- analyzer {} ({}): {} file(s), {} validated resource(s), {} diagnostic(s)",
            md(&analyzer.tool),
            tag(&analyzer.status),
            analyzer.files.len(),
            analyzer.validated_resources,
            analyzer.diagnostics_count,
        );
        for lim in &analyzer.limitations {
            let _ = writeln!(out, "  - limitation: {}", md(lim));
        }
    }

    for imported in &facts.imported_infra {
        let _ = writeln!(out, "- imported CI infra: {}", md(imported));
    }

    for pkg in &facts.unmapped_packages {
        let _ = writeln!(out, "- unmapped package: {}", md(pkg));
    }

    for lim in &facts.limitations {
        let _ = writeln!(out, "- limitation: {}", md(lim));
    }
}
