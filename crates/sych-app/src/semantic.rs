//! Semantic facts from pinned language servers and diagnostics of pinned linters, downloaded
//! and cached on first use.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::Context;

use sych_adapters::git::LocalSnapshot;
use sych_adapters::semantic::{self, Options};
use sych_adapters::tools::{ToolCache, ToolError, default_cache_root};
use sych_adapters::{architecture, deploy_context, lint};
use sych_core::architecture::ArchitectureFacts;
use sych_core::config::{ArchitectureSettings, Tooling};
use sych_core::deploy_context::{DeployContextFacts, DeployContextSettings};
use sych_core::rule_checks::ScipProject;
use sych_core::{CiFacts, LintFacts, RepoPath, SemanticFacts};

use crate::args::Switch;
use crate::errors::Failure;
use crate::storage::block_on;

/// Facts for every side and language of `snap`. Dependencies are installed only when
/// `tooling` says so, in its sandbox.
pub fn collect_facts(
    snap: &LocalSnapshot,
    tooling: &Tooling,
) -> anyhow::Result<Vec<SemanticFacts>> {
    collect_facts_filtered(snap, tooling, None)
}

/// Like [`collect_facts`], narrowing language-server queries to `only_paths`.
pub fn collect_facts_for_paths(
    snap: &LocalSnapshot,
    tooling: &Tooling,
    only_paths: &BTreeSet<RepoPath>,
) -> anyhow::Result<Vec<SemanticFacts>> {
    collect_facts_filtered(snap, tooling, Some(only_paths))
}

fn collect_facts_filtered(
    snap: &LocalSnapshot,
    tooling: &Tooling,
    only_paths: Option<&BTreeSet<RepoPath>>,
) -> anyhow::Result<Vec<SemanticFacts>> {
    let root = default_cache_root()
        .ok_or_else(|| Failure::invalid("no tool cache directory (set SYCH_TOOLS_DIR or HOME)"))?;
    let state_dir = state_dir(&root);
    let semantic_cache = state_dir.join("semantic");
    let cache = ToolCache::new(root);
    let resolve = |tool, target: &str| {
        block_on(cache.ensure(tool, target))
            .map_err(|_| ToolError::Download("cannot start runtime".into()))?
    };
    let options = Options {
        resolve: &resolve,
        cache: Some(&semantic_cache),
        tooling,
        state_dir: &state_dir,
    };
    semantic::collect_for_paths(snap, &options, only_paths).context("semantic facts")
}

/// Pinned linters on the head's changed files and easement on the projects the diff touches;
/// a tool that cannot be fetched is reported in its facts, never fatal. easement installs
/// dependencies only when `tooling` says so, in its sandbox.
pub fn collect_lint(snap: &LocalSnapshot, tooling: &Tooling) -> anyhow::Result<Vec<LintFacts>> {
    let root = default_cache_root()
        .ok_or_else(|| Failure::invalid("no tool cache directory (set SYCH_TOOLS_DIR or HOME)"))?;
    let state_dir = state_dir(&root);
    let cache = ToolCache::new(root);
    let resolve = |tool, target: &str| {
        block_on(cache.ensure(tool, target))
            .map_err(|_| ToolError::Download("cannot start runtime".into()))?
    };
    let options = Options {
        resolve: &resolve,
        cache: None,
        tooling,
        state_dir: &state_dir,
    };
    Ok(lint::collect(snap, &options))
}

/// The architecture checks of each project the change touches, on both sides, with pinned
/// SCIP indexers; a tool that cannot be fetched is reported in its facts, never fatal.
pub fn collect_architecture(
    snap: &LocalSnapshot,
    tooling: &Tooling,
    settings: &ArchitectureSettings,
    fixture_paths: &[String],
) -> anyhow::Result<Vec<ArchitectureFacts>> {
    Ok(collect_architecture_with_scip(snap, tooling, settings, fixture_paths, false)?.0)
}

/// Collects architecture facts and optional SCIP project models for deterministic `check:`
/// matchers from one SCIP indexing pass.
pub fn collect_architecture_with_scip(
    snap: &LocalSnapshot,
    tooling: &Tooling,
    settings: &ArchitectureSettings,
    fixture_paths: &[String],
    need_scip: bool,
) -> anyhow::Result<(Vec<ArchitectureFacts>, Vec<ScipProject>)> {
    if !settings.enabled && !need_scip {
        return Ok((Vec::new(), Vec::new()));
    }

    let root = default_cache_root()
        .ok_or_else(|| Failure::invalid("no tool cache directory (set SYCH_TOOLS_DIR or HOME)"))?;
    let state_dir = state_dir(&root);
    let cache = ToolCache::new(root);
    let resolve = |tool, target: &str| {
        block_on(cache.ensure(tool, target))
            .map_err(|_| ToolError::Download("cannot start runtime".into()))?
    };
    let options = Options {
        resolve: &resolve,
        cache: None,
        tooling,
        state_dir: &state_dir,
    };
    Ok(architecture::facts_with_scip(
        snap,
        &options,
        settings,
        fixture_paths,
        need_scip,
    ))
}

/// Collects bounded deployment, permission and observability context from the pinned snapshot,
/// reusing pinned #246 analyzers when `semantic` is `Switch::On` and `settings.run_analyzers`.
#[expect(
    clippy::too_many_arguments,
    reason = "bridges snapshot, trusted policy, existing facts and tooling cache"
)]
pub fn collect_deploy_context(
    snap: &LocalSnapshot,
    settings: &DeployContextSettings,
    scip_projects: &[ScipProject],
    existing_lint: &[LintFacts],
    ci: &[CiFacts],
    fixture_paths: &[String],
    tooling: &Tooling,
    semantic: Switch,
) -> Option<DeployContextFacts> {
    if !settings.enabled || snap.snapshot.is_project() {
        return None;
    }

    if semantic == Switch::On
        && settings.run_analyzers
        && let Some(root) = default_cache_root()
    {
        let state_dir = state_dir(&root);
        let cache = ToolCache::new(root);
        let resolve = |tool, target: &str| {
            block_on(cache.ensure(tool, target))
                .map_err(|_| ToolError::Download("cannot start runtime".into()))?
        };
        let options = Options {
            resolve: &resolve,
            cache: None,
            tooling,
            state_dir: &state_dir,
        };
        return deploy_context::collect(
            snap,
            settings,
            scip_projects,
            existing_lint,
            ci,
            fixture_paths,
            Some(&options),
        );
    }

    deploy_context::collect(
        snap,
        settings,
        scip_projects,
        existing_lint,
        ci,
        fixture_paths,
        None,
    )
}

/// Sych-owned install state beside the tool cache, or under it when the cache root's parent is
/// not a named directory (`tools`, `./tools`, `../tools`, `/tools`): a bare `.` or `..` never
/// becomes the state directory.
fn state_dir(root: &Path) -> PathBuf {
    root.parent()
        .filter(|p| p.file_name().is_some())
        .map_or_else(|| root.join("state"), Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_state_never_lands_in_the_working_directory() {
        assert_eq!(
            state_dir(Path::new("/home/u/.cache/sych/tools")),
            Path::new("/home/u/.cache/sych")
        );
        for relative in ["tools", "./tools", "../tools"] {
            assert_eq!(
                state_dir(Path::new(relative)),
                Path::new(relative).join("state")
            );
        }
        assert_eq!(state_dir(Path::new("/")), Path::new("/state"));
    }
}
