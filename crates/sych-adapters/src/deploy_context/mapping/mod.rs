//! Monorepo package-to-service mapping:
//! Tier 1 — explicit trusted `.sych/config.yaml` `deploy_context.services`,
//! Tier 2 — package manifests (`Cargo.toml`, `package.json`, `go.mod`, `pyproject.toml`,
//!          `catalog-info.yaml`) and bounded workspace/SCIP dependency propagation,
//! Tier 3 — directory conventions (`services/<x>`, `apps/<x>`, `cmd/<x>`) with generic-name
//!          collision protection.

mod parsers;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use sych_core::deploy_context::{DeployContextSettings, MappingSource, ServiceMapping};
use sych_core::rule_checks::ScipProject;
use sych_core::{PathClass, RepoPath, classify, glob_match};

use crate::git::LocalSnapshot;

const GENERIC_NAMES: &[&str] = &[
    "src", "lib", "pkg", "pkgs", "packages", "app", "apps", "api", "web", "server", "service",
    "services", "common", "shared", "core", "internal", "utils", "util", "helper", "helpers",
    "infra", "deploy", "config", "cmd", "bin", "root", "main", "test", "tests", "client", "worker",
    "backend", "frontend", "ui", "db", "data", "types", "models", "proto", "sdk",
];

pub(super) const SERVICE_PARENTS: &[&str] =
    &["services", "apps", "microservices", "workers", "cmd"];

/// A discovered package or service unit in the pinned HEAD tree.
#[derive(Debug, Clone)]
pub(crate) struct Package {
    pub(crate) dir: String,
    pub(crate) name: String,
    pub(crate) raw_name: String,
    pub(crate) tokens: BTreeSet<String>,
    pub(crate) path_deps: Vec<String>,
    pub(crate) pkg_deps: Vec<String>,
    pub(crate) from_manifest: bool,
}

/// One resolved service ready for bounded deployment/permission/observability retrieval.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedService {
    pub(crate) name: String,
    pub(crate) source: MappingSource,
    pub(crate) package_dirs: Vec<String>,
    pub(crate) tokens: BTreeSet<String>,
    pub(crate) changed_paths: Vec<RepoPath>,
    pub(crate) explicit: Option<ServiceMapping>,
}

pub(crate) struct MappingOutcome {
    pub(crate) services: Vec<ResolvedService>,
    pub(crate) unmapped_packages: Vec<String>,
    pub(crate) limitations: Vec<String>,
}

/// Maps changed files in `snapshot` to at most `settings.max_services` owning services.
pub(crate) fn resolve_services(
    snapshot: &LocalSnapshot,
    settings: &DeployContextSettings,
    all_paths: &[RepoPath],
    scip_projects: &[ScipProject],
    fixture_paths: &[String],
    has_repo_infra_or_obs: bool,
) -> MappingOutcome {
    let packages = parsers::discover_packages(snapshot, all_paths);
    let (mut by_name, unmatched_changed) =
        resolve_explicit_services(snapshot, settings, &packages, fixture_paths);
    let (direct_or_dep, unmapped_packages) = resolve_inferred_services(
        &unmatched_changed,
        &packages,
        all_paths,
        scip_projects,
        has_repo_infra_or_obs,
    );

    for (name, svc) in direct_or_dep {
        by_name.entry(name).or_insert(svc);
    }

    let max_services = usize::try_from(settings.max_services).unwrap_or(usize::MAX);
    let mut services: Vec<ResolvedService> = by_name.into_values().collect();
    services.sort_by(|a, b| {
        (a.source != MappingSource::ExplicitPolicy, &a.name)
            .cmp(&(b.source != MappingSource::ExplicitPolicy, &b.name))
    });

    let mut limitations = Vec::new();
    if services.len() > max_services {
        let omitted: Vec<String> = services.drain(max_services..).map(|s| s.name).collect();
        limitations.push(format!(
            "SERVICE_FANOUT_TRUNCATED: {} additional matched service(s) omitted by \
             deploy_context.max_services ({}): {}",
            omitted.len(),
            settings.max_services,
            omitted.join(", ")
        ));
    }

    for pkg in &unmapped_packages {
        limitations.push(format!(
            "DEPLOY_CONTEXT_UNMAPPED: changed package `{pkg}` did not map to a deployment \
             service; declare an explicit entry under deploy_context.services in .sych/config.yaml"
        ));
    }

    MappingOutcome {
        services,
        unmapped_packages,
        limitations,
    }
}

fn resolve_explicit_services(
    snapshot: &LocalSnapshot,
    settings: &DeployContextSettings,
    packages: &[Package],
    fixture_paths: &[String],
) -> (BTreeMap<String, ResolvedService>, Vec<RepoPath>) {
    let mut by_name: BTreeMap<String, ResolvedService> = BTreeMap::new();
    let mut unmatched_changed: Vec<RepoPath> = Vec::new();

    for file in &snapshot.manifest.files {
        if file.hidden() {
            continue;
        }

        let Some(side) = file.new.as_ref().or(file.old.as_ref()) else {
            continue;
        };
        let path = &side.path;
        if fixture_paths.iter().any(|g| glob_match(g, path.as_str()))
            || classify(path.as_str(), false) == PathClass::Test
        {
            continue;
        }

        let mut matched_explicit = false;
        for svc in &settings.services {
            if svc.packages.iter().any(|g| glob_match(g, path.as_str())) {
                matched_explicit = true;
                let entry = by_name
                    .entry(svc.name.clone())
                    .or_insert_with(|| ResolvedService {
                        name: svc.name.clone(),
                        source: MappingSource::ExplicitPolicy,
                        package_dirs: Vec::new(),
                        tokens: service_tokens(&svc.name),
                        changed_paths: Vec::new(),
                        explicit: Some(svc.clone()),
                    });
                push_unique(&mut entry.changed_paths, path.clone());
                if let Some(pkg) = enclosing_package(packages, path.as_str()) {
                    push_unique(&mut entry.package_dirs, pkg.dir.clone());
                }
            }
        }
        if !matched_explicit {
            unmatched_changed.push(path.clone());
        }
    }

    (by_name, unmatched_changed)
}

fn resolve_inferred_services(
    unmatched_changed: &[RepoPath],
    packages: &[Package],
    all_paths: &[RepoPath],
    scip_projects: &[ScipProject],
    has_repo_infra_or_obs: bool,
) -> (BTreeMap<String, ResolvedService>, Vec<String>) {
    let mut direct_or_dep: BTreeMap<String, ResolvedService> = BTreeMap::new();
    let mut unmapped_packages = Vec::new();

    for path in unmatched_changed {
        let Some(pkg) = enclosing_package(packages, path.as_str()) else {
            if let Some(svc_name) = infra_dir_service_name(path.as_str()) {
                let entry =
                    direct_or_dep
                        .entry(svc_name.clone())
                        .or_insert_with(|| ResolvedService {
                            name: svc_name.clone(),
                            source: MappingSource::DirectoryConvention,
                            package_dirs: Vec::new(),
                            tokens: service_tokens(&svc_name),
                            changed_paths: Vec::new(),
                            explicit: None,
                        });
                push_unique(&mut entry.changed_paths, path.clone());
            }

            continue;
        };

        if has_package_infra(pkg, all_paths) || is_service_dir(&pkg.dir) {
            let source = if pkg.from_manifest {
                MappingSource::PackageManifest
            } else {
                MappingSource::DirectoryConvention
            };
            let entry = direct_or_dep
                .entry(pkg.name.clone())
                .or_insert_with(|| ResolvedService {
                    name: pkg.name.clone(),
                    source,
                    package_dirs: vec![pkg.dir.clone()],
                    tokens: pkg.tokens.clone(),
                    changed_paths: Vec::new(),
                    explicit: None,
                });
            push_unique(&mut entry.package_dirs, pkg.dir.clone());
            push_unique(&mut entry.changed_paths, path.clone());
            continue;
        }

        let dependents = dependent_services(pkg, packages, all_paths, scip_projects);
        if !dependents.is_empty() {
            for dep in dependents {
                let entry =
                    direct_or_dep
                        .entry(dep.name.clone())
                        .or_insert_with(|| ResolvedService {
                            name: dep.name.clone(),
                            source: MappingSource::WorkspaceDependency,
                            package_dirs: vec![dep.dir.clone()],
                            tokens: dep.tokens.clone(),
                            changed_paths: Vec::new(),
                            explicit: None,
                        });
                push_unique(&mut entry.package_dirs, dep.dir.clone());
                push_unique(&mut entry.changed_paths, path.clone());
            }
            continue;
        }

        if has_repo_infra_or_obs && !pkg.dir.is_empty() {
            push_unique(&mut unmapped_packages, pkg.dir.clone());
        }
    }

    (direct_or_dep, unmapped_packages)
}

fn enclosing_package<'a>(packages: &'a [Package], path: &str) -> Option<&'a Package> {
    packages
        .iter()
        .filter(|p| path_in_dir(path, &p.dir))
        .max_by_key(|p| p.dir.len())
}

pub(crate) fn path_in_dir(path: &str, dir: &str) -> bool {
    if dir.is_empty() {
        return true;
    }

    path == dir
        || path
            .strip_prefix(dir)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn is_service_dir(dir: &str) -> bool {
    let parts: Vec<&str> = dir.split('/').collect();
    parts.len() >= 2 && SERVICE_PARENTS.contains(&parts[parts.len() - 2])
}

fn has_package_infra(pkg: &Package, all_paths: &[RepoPath]) -> bool {
    all_paths.iter().any(|p| {
        let s = p.as_str();
        if !is_infra_or_obs_candidate_path(s) {
            return false;
        }

        (!pkg.dir.is_empty() && path_in_dir(s, &pkg.dir))
            || (!pkg.tokens.is_empty() && path_matches_tokens(s, &pkg.tokens))
    })
}

fn dependent_services<'a>(
    lib_pkg: &Package,
    packages: &'a [Package],
    all_paths: &[RepoPath],
    scip_projects: &[ScipProject],
) -> Vec<&'a Package> {
    let mut dependents = Vec::new();
    for other in packages {
        if other.dir == lib_pkg.dir {
            continue;
        }

        let manifest_dep = (!lib_pkg.dir.is_empty() && other.path_deps.contains(&lib_pkg.dir))
            || other.pkg_deps.contains(&lib_pkg.raw_name)
            || other.pkg_deps.contains(&lib_pkg.name);
        let scip_dep = !manifest_dep && scip_depends_on(scip_projects, &other.dir, &lib_pkg.dir);
        if (manifest_dep || scip_dep)
            && (is_service_dir(&other.dir) || has_package_infra(other, all_paths))
        {
            dependents.push(other);
        }
    }
    dependents.sort_by(|a, b| a.name.cmp(&b.name));
    dependents
}

fn scip_depends_on(scip_projects: &[ScipProject], from_dir: &str, to_dir: &str) -> bool {
    if from_dir.is_empty() || to_dir.is_empty() {
        return false;
    }

    scip_projects.iter().any(|proj| {
        let Some(model) = &proj.model else {
            return false;
        };
        model.references.iter().any(|r| {
            let from_path = &model.files[r.file.index()].path;
            let Some(target_file) = model.items[r.item.index()].file else {
                return false;
            };
            let to_path = &model.files[target_file.index()].path;
            path_in_dir(from_path, from_dir) && path_in_dir(to_path, to_dir)
        })
    })
}

fn infra_dir_service_name(path: &str) -> Option<String> {
    const INFRA_CONTAINERS: &[&str] = &[
        "deploy",
        "k8s",
        "kubernetes",
        "manifests",
        "helm",
        "charts",
        "infra",
        "ops",
        "terraform",
        "monitoring",
        "alerts",
        "observability",
        "prometheus",
        "grafana",
        "slo",
        "rbac",
        "iam",
    ];
    let parts: Vec<&str> = path.split('/').collect();
    for (i, seg) in parts.iter().enumerate() {
        if matches!(
            *seg,
            "deploy" | "k8s" | "manifests" | "helm" | "charts" | "infra" | "ops"
        ) {
            let mut j = i + 1;
            while j + 1 < parts.len() && INFRA_CONTAINERS.contains(&parts[j]) {
                j += 1;
            }
            if j + 1 < parts.len() && !is_generic_name(parts[j]) {
                return Some(parts[j].to_owned());
            }
        }
    }
    None
}

pub(crate) fn is_infra_or_obs_candidate_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    name.starts_with("dockerfile")
        || name == "containerfile"
        || name.ends_with(".dockerfile")
        || Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("tf"))
        || name == "chart.yaml"
        || name == "kustomization.yaml"
        || name == "kustomization.yml"
        || name.starts_with("docker-compose")
        || lower.split('/').any(|seg| {
            matches!(
                seg,
                "deploy"
                    | "k8s"
                    | "kubernetes"
                    | "manifests"
                    | "helm"
                    | "charts"
                    | "infra"
                    | "terraform"
                    | "ops"
                    | "monitoring"
                    | "alerts"
                    | "observability"
                    | "prometheus"
                    | "grafana"
                    | "slo"
                    | "rbac"
                    | "iam"
            )
        })
        || name.contains("alert")
        || name.contains("monitor")
        || name.contains("prometheus")
        || name.contains("grafana")
        || name.contains("rbac")
        || name.contains("iam")
}

/// Normalizes a service/package name into non-generic identity tokens (`orders-service` ->
/// `{"orders-service", "orders"}`).
pub(crate) fn service_tokens(raw: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let clean = raw
        .trim()
        .rsplit_once('/')
        .map_or(raw.trim(), |(_, tail)| tail)
        .to_ascii_lowercase();
    let normalized = clean.replace('_', "-");
    if !normalized.is_empty() && !is_generic_name(&normalized) {
        out.insert(normalized.clone());
    }

    for suffix in ["-service", "-svc", "-app", "-api", "-worker", "-server"] {
        if let Some(stem) = normalized.strip_suffix(suffix)
            && stem.len() >= 4
            && !is_generic_name(stem)
        {
            out.insert(stem.to_owned());
        }
    }
    out
}

pub(crate) fn is_generic_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.len() < 3 || GENERIC_NAMES.contains(&lower.as_str())
}

pub(crate) fn path_matches_tokens(path: &str, tokens: &BTreeSet<String>) -> bool {
    if tokens.is_empty() {
        return false;
    }

    let lower = path.to_ascii_lowercase().replace('_', "-");
    lower.split('/').any(|seg| {
        let stem = seg.split('.').next().unwrap_or(seg);
        tokens.iter().any(|tok| token_matches_identifier(stem, tok))
    })
}

pub(crate) fn token_matches_identifier(haystack: &str, token: &str) -> bool {
    let hay = haystack.to_ascii_lowercase().replace('_', "-");
    let tok = token.to_ascii_lowercase().replace('_', "-");
    if tok.is_empty() {
        return false;
    }

    if hay == tok {
        return true;
    }

    let bytes = hay.as_bytes();
    let mut offset = 0;
    while let Some(pos) = hay[offset..].find(&tok) {
        let start = offset + pos;
        let end = start + tok.len();
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }

        let step = hay[start..].chars().next().map_or(1, char::len_utf8);
        offset = start + step;
    }
    false
}

fn push_unique<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}
