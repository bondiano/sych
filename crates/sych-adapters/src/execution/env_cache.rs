//! Scoped clean template cache and disposable per-trial workspaces (`#372`).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sych_core::runtime_env::{EnvironmentPrepMode, EnvironmentRecipe, EnvironmentSpec};
use sych_core::{EnvironmentId, SourceSide, Timestamp, sha256};
use tempfile::TempDir;

use crate::git::LocalSnapshot;

use super::env_prepare::{ENV_SETUP_FAILED_PREFIX, EnvironmentPreparer};
use super::runner::{MAX_BLOB_BYTES, RESET_FAILED_PREFIX};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TemplateManifest {
    environment_id: EnvironmentId,
    tenant_id: String,
    access_scope: String,
    recipe_name: String,
    created_at: i64,
    expires_at: i64,
}

/// Handle to a verified clean scoped template ready to be cloned into disposable trial workspaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedTemplate {
    pub environment_id: EnvironmentId,
    pub template_dir: PathBuf,
    pub mode: EnvironmentPrepMode,
    pub prep_duration_ms: u64,
}

/// Disposable per-trial workspace combining a fresh copy of the clean template with one
/// materialized revision (`DIFF_BASE` or `HEAD`). Dropping it discards all mutable state.
pub struct TrialWorkspace {
    _dir: TempDir,
    pub root: PathBuf,
    pub workspace: PathBuf,
    pub env_dir: PathBuf,
    pub left_out: usize,
    pub environment_id: EnvironmentId,
    pub prep_mode: EnvironmentPrepMode,
    pub prep_duration_ms: u64,
}

/// Host-local cache of clean, tenant- and scope-isolated environment templates keyed by
/// `(tenant_id, access_scope, environment_id)`.
#[derive(Debug, Clone)]
pub struct TemplateCache {
    root: PathBuf,
}

impl TemplateCache {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn slot_dir(&self, tenant_id: &str, access_scope: &str, env_id: &EnvironmentId) -> PathBuf {
        let t = sha256(tenant_id.as_bytes()).hex().to_owned();
        let s = sha256(access_scope.as_bytes()).hex().to_owned();
        self.root.join(t).join(s).join(env_id.as_digest().hex())
    }

    /// Reuses an existing valid clean template matching `(tenant_id, access_scope, env_id)` or
    /// prepares a fresh one via `preparer` on a cold miss.
    #[expect(
        clippy::too_many_arguments,
        reason = "scoped template lookup and cold prep inputs"
    )]
    pub fn prepare_or_reuse(
        &self,
        tenant_id: &str,
        access_scope: &str,
        spec: &EnvironmentSpec,
        recipe: &EnvironmentRecipe,
        snapshot: &LocalSnapshot,
        preparer: &dyn EnvironmentPreparer,
        now: Timestamp,
    ) -> Result<PreparedTemplate, String> {
        let env_id = spec.environment_id();
        let slot = self.slot_dir(tenant_id, access_scope, &env_id);
        let content_dir = slot.join("template");
        let manifest_path = slot.join("manifest.json");
        let at = now.as_second();

        if let Ok(raw) = fs::read_to_string(&manifest_path)
            && let Ok(manifest) = serde_json::from_str::<TemplateManifest>(&raw)
            && manifest.environment_id == env_id
            && manifest.tenant_id == tenant_id
            && manifest.access_scope == access_scope
            && manifest.expires_at > at
            && content_dir.is_dir()
        {
            return Ok(PreparedTemplate {
                environment_id: env_id,
                template_dir: content_dir,
                mode: EnvironmentPrepMode::WarmReused,
                prep_duration_ms: 0,
            });
        }

        let staging_parent = self.root.join(".staging");
        fs::create_dir_all(&staging_parent)
            .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} create staging root: {e}"))?;
        let staging = tempfile::tempdir_in(&staging_parent)
            .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} create staging dir: {e}"))?;
        let staged_template = staging.path().join("template");
        let started = Instant::now();
        preparer.prepare(recipe, spec, snapshot, &staged_template)?;
        let prep_duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

        let manifest = TemplateManifest {
            environment_id: env_id.clone(),
            tenant_id: tenant_id.to_owned(),
            access_scope: access_scope.to_owned(),
            recipe_name: recipe.name.clone(),
            created_at: at,
            expires_at: at + i64::from(recipe.template_ttl_seconds),
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} encode manifest: {e}"))?;
        fs::write(staging.path().join("manifest.json"), manifest_bytes)
            .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} write manifest: {e}"))?;

        if let Some(parent) = slot.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("{ENV_SETUP_FAILED_PREFIX} create slot parent: {e}"))?;
        }

        if slot.exists() {
            let _ = fs::remove_dir_all(&slot);
        }

        let staged_path = staging.keep();
        if fs::rename(&staged_path, &slot).is_err() {
            let _ = fs::remove_dir_all(&staged_path);
            if !content_dir.is_dir() {
                return Err(format!(
                    "{ENV_SETUP_FAILED_PREFIX} failed to publish clean template `{env_id}`"
                ));
            }
        }

        Ok(PreparedTemplate {
            environment_id: env_id,
            template_dir: content_dir,
            mode: EnvironmentPrepMode::ColdPrepared,
            prep_duration_ms,
        })
    }

    /// Materializes `side` of `snapshot` alongside a fresh writable copy of `prepared`'s clean
    /// template so concurrent or repeated trials never share mutable state.
    pub fn materialize_trial(
        &self,
        prepared: &PreparedTemplate,
        snapshot: &LocalSnapshot,
        side: SourceSide,
    ) -> Result<TrialWorkspace, String> {
        let reset_err = |msg: String| format!("{RESET_FAILED_PREFIX} {msg}");
        let dir = tempfile::tempdir().map_err(|e| reset_err(e.to_string()))?;
        let root = dir
            .path()
            .canonicalize()
            .map_err(|e| reset_err(e.to_string()))?;
        let workspace = root.join("src");
        let env_dir = root.join("env");
        fs::create_dir(&workspace).map_err(|e| reset_err(e.to_string()))?;
        copy_dir_recursive(&prepared.template_dir, &env_dir)
            .map_err(|e| reset_err(format!("copy clean template: {e}")))?;
        let written = snapshot
            .materialize(side, &workspace, MAX_BLOB_BYTES)
            .map_err(|e| reset_err(e.to_string()))?;
        let left_out = written.skipped.len() + written.tool_configs.len() + written.over_budget;
        Ok(TrialWorkspace {
            _dir: dir,
            root,
            workspace,
            env_dir,
            left_out,
            environment_id: prepared.environment_id.clone(),
            prep_mode: prepared.mode,
            prep_duration_ms: prepared.prep_duration_ms,
        })
    }

    /// Removes a specific cached template directory from disk.
    pub fn invalidate(&self, tenant_id: &str, access_scope: &str, env_id: &EnvironmentId) -> bool {
        let slot = self.slot_dir(tenant_id, access_scope, env_id);
        slot.exists() && fs::remove_dir_all(&slot).is_ok()
    }

    /// Reclaims all expired templates under the cache root at `now`; returns count removed.
    pub fn reclaim_expired(&self, now: Timestamp) -> usize {
        let at = now.as_second();
        let mut removed = 0usize;
        let Ok(tenants) = fs::read_dir(&self.root) else {
            return 0;
        };
        for tenant_entry in tenants.flatten() {
            if tenant_entry.file_name() == ".staging" || !tenant_entry.path().is_dir() {
                continue;
            }

            let Ok(scopes) = fs::read_dir(tenant_entry.path()) else {
                continue;
            };
            for scope_entry in scopes.flatten() {
                let Ok(envs) = fs::read_dir(scope_entry.path()) else {
                    continue;
                };
                for env_entry in envs.flatten() {
                    let manifest_path = env_entry.path().join("manifest.json");
                    let expired = fs::read_to_string(&manifest_path)
                        .ok()
                        .and_then(|raw| serde_json::from_str::<TemplateManifest>(&raw).ok())
                        .is_none_or(|m| m.expires_at <= at);
                    if expired && fs::remove_dir_all(env_entry.path()).is_ok() {
                        removed += 1;
                    }
                }
            }
        }
        removed
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let target = dst.join(entry.file_name());
        let ty = entry.file_type().map_err(|e| e.to_string())?;
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if ty.is_file() {
            fs::copy(entry.path(), &target).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
