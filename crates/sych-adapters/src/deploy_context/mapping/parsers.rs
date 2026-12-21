//! Package manifest parsers (`Cargo.toml`, `package.json`, `go.mod`, `pyproject.toml`,
//! Backstage `catalog-info.yaml`) and convention service directory discovery on `HEAD`.

use std::collections::BTreeMap;

use serde_json::Value;
use sych_core::{RepoPath, SourceSide};

use super::{Package, SERVICE_PARENTS, is_generic_name, service_tokens};
use crate::git::LocalSnapshot;

pub(super) fn discover_packages(snapshot: &LocalSnapshot, all_paths: &[RepoPath]) -> Vec<Package> {
    let mut by_dir: BTreeMap<String, Package> = BTreeMap::new();

    for path in all_paths {
        let s = path.as_str();
        let (dir, name) = s.rsplit_once('/').unwrap_or(("", s));
        match name {
            "Cargo.toml" => {
                if let Ok((_, text)) = snapshot.blob(SourceSide::Head, path)
                    && let Some(pkg) = parse_cargo_toml(dir, &text)
                {
                    by_dir.insert(dir.to_owned(), pkg);
                }
            }
            "package.json" => {
                if let Ok((_, text)) = snapshot.blob(SourceSide::Head, path)
                    && let Some(pkg) = parse_package_json(dir, &text)
                {
                    by_dir.entry(dir.to_owned()).or_insert(pkg);
                }
            }
            "go.mod" => {
                if let Ok((_, text)) = snapshot.blob(SourceSide::Head, path)
                    && let Some(pkg) = parse_go_mod(dir, &text)
                {
                    by_dir.entry(dir.to_owned()).or_insert(pkg);
                }
            }
            "pyproject.toml" => {
                if let Ok((_, text)) = snapshot.blob(SourceSide::Head, path)
                    && let Some(pkg) = parse_pyproject_toml(dir, &text)
                {
                    by_dir.entry(dir.to_owned()).or_insert(pkg);
                }
            }
            "catalog-info.yaml" | "catalog-info.yml" => {
                if let Ok((_, text)) = snapshot.blob(SourceSide::Head, path)
                    && let Some(pkg) = parse_backstage_catalog(dir, &text)
                {
                    by_dir.insert(dir.to_owned(), pkg);
                }
            }
            _ => {}
        }
    }

    // Add convention service dirs (`services/<svc>`, `apps/<svc>`, `cmd/<svc>`) not already
    // represented by a manifest.
    for path in all_paths {
        let parts: Vec<&str> = path.as_str().split('/').collect();
        for (i, seg) in parts.iter().enumerate() {
            if SERVICE_PARENTS.contains(seg)
                && let Some(svc) = parts.get(i + 1)
                && parts.len() > i + 2
                && !is_generic_name(svc)
            {
                let dir = parts[..=i + 1].join("/");
                by_dir.entry(dir.clone()).or_insert_with(|| Package {
                    dir,
                    name: (*svc).to_owned(),
                    raw_name: (*svc).to_owned(),
                    tokens: service_tokens(svc),
                    path_deps: Vec::new(),
                    pkg_deps: Vec::new(),
                    from_manifest: false,
                });
            }
        }
    }

    by_dir.into_values().collect()
}

fn parse_cargo_toml(dir: &str, text: &str) -> Option<Package> {
    let table = text.parse::<toml::Table>().ok()?;
    let package = table.get("package")?.as_table()?;
    let raw_name = package.get("name")?.as_str()?.trim().to_owned();
    if raw_name.is_empty() {
        return None;
    }

    let mut tokens = service_tokens(&raw_name);
    if let Some(dir_leaf) = dir.rsplit('/').next().filter(|d| !d.is_empty()) {
        tokens.extend(service_tokens(dir_leaf));
    }

    if let Some(bins) = table.get("bin").and_then(toml::Value::as_array) {
        for bin in bins {
            if let Some(bn) = bin.get("name").and_then(toml::Value::as_str) {
                tokens.extend(service_tokens(bn));
            }
        }
    }

    let mut path_deps = Vec::new();
    let mut pkg_deps = Vec::new();
    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(deps) = table.get(section).and_then(toml::Value::as_table) {
            for (dep_name, spec) in deps {
                pkg_deps.push(dep_name.clone());
                if let Some(rel) = spec.get("path").and_then(toml::Value::as_str)
                    && let Some(resolved) = resolve_relative_dir(dir, rel)
                {
                    path_deps.push(resolved);
                }
            }
        }
    }

    Some(Package {
        dir: dir.to_owned(),
        name: raw_name.clone(),
        raw_name,
        tokens,
        path_deps,
        pkg_deps,
        from_manifest: true,
    })
}

fn parse_package_json(dir: &str, text: &str) -> Option<Package> {
    let val: Value = serde_json::from_str(text).ok()?;
    let raw_name = val.get("name")?.as_str()?.trim().to_owned();
    if raw_name.is_empty() {
        return None;
    }

    let short = raw_name
        .rsplit_once('/')
        .map_or(raw_name.as_str(), |(_, tail)| tail)
        .to_owned();
    let mut tokens = service_tokens(&short);
    if let Some(dir_leaf) = dir.rsplit('/').next().filter(|d| !d.is_empty()) {
        tokens.extend(service_tokens(dir_leaf));
    }

    let mut path_deps = Vec::new();
    let mut pkg_deps = Vec::new();
    for section in ["dependencies", "optionalDependencies", "peerDependencies"] {
        if let Some(deps) = val.get(section).and_then(Value::as_object) {
            for (dep_name, spec) in deps {
                let spec_str = spec.as_str().unwrap_or_default();
                if spec_str.starts_with("workspace:") {
                    pkg_deps.push(dep_name.clone());
                } else if let Some(rel) = spec_str.strip_prefix("file:")
                    && let Some(resolved) = resolve_relative_dir(dir, rel)
                {
                    path_deps.push(resolved);
                } else {
                    pkg_deps.push(dep_name.clone());
                }
            }
        }
    }

    Some(Package {
        dir: dir.to_owned(),
        name: short,
        raw_name,
        tokens,
        path_deps,
        pkg_deps,
        from_manifest: true,
    })
}

fn parse_go_mod(dir: &str, text: &str) -> Option<Package> {
    let module = text.lines().find_map(|l| {
        l.trim()
            .strip_prefix("module ")
            .map(str::trim)
            .filter(|m| !m.is_empty())
    })?;
    let tail = module.rsplit('/').next().unwrap_or(module).to_owned();
    let mut tokens = service_tokens(&tail);
    if let Some(dir_leaf) = dir.rsplit('/').next().filter(|d| !d.is_empty()) {
        tokens.extend(service_tokens(dir_leaf));
    }

    Some(Package {
        dir: dir.to_owned(),
        name: tail,
        raw_name: module.to_owned(),
        tokens,
        path_deps: Vec::new(),
        pkg_deps: Vec::new(),
        from_manifest: true,
    })
}

fn parse_pyproject_toml(dir: &str, text: &str) -> Option<Package> {
    let table = text.parse::<toml::Table>().ok()?;
    let raw_name = table
        .get("project")
        .and_then(|p| p.get("name"))
        .and_then(toml::Value::as_str)
        .or_else(|| {
            table
                .get("tool")
                .and_then(|t| t.get("poetry"))
                .and_then(|p| p.get("name"))
                .and_then(toml::Value::as_str)
        })?
        .trim()
        .to_owned();
    if raw_name.is_empty() {
        return None;
    }

    let mut tokens = service_tokens(&raw_name);
    if let Some(dir_leaf) = dir.rsplit('/').next().filter(|d| !d.is_empty()) {
        tokens.extend(service_tokens(dir_leaf));
    }

    Some(Package {
        dir: dir.to_owned(),
        name: raw_name.clone(),
        raw_name,
        tokens,
        path_deps: Vec::new(),
        pkg_deps: Vec::new(),
        from_manifest: true,
    })
}

fn parse_backstage_catalog(dir: &str, text: &str) -> Option<Package> {
    let options = serde_saphyr::options! {
        with_snippet: false,
        strict_booleans: true,
        leading_zero_numbers_as_strings: true,
        non_finite_float_policy: serde_saphyr::NonFiniteFloatPolicy::PassThrough,
    };
    let doc: Value = serde_saphyr::from_str_with_options(text, options).ok()?;
    let name = doc
        .get("metadata")
        .and_then(|m| m.get("name"))
        .and_then(Value::as_str)?
        .trim()
        .to_owned();
    if name.is_empty() {
        return None;
    }

    let tokens = service_tokens(&name);
    Some(Package {
        dir: dir.to_owned(),
        name: name.clone(),
        raw_name: name,
        tokens,
        path_deps: Vec::new(),
        pkg_deps: Vec::new(),
        from_manifest: true,
    })
}

fn resolve_relative_dir(base_dir: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = if base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').collect()
    };
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}
