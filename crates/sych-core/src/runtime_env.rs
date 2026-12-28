//! Reproducible runtime environment recipes, immutable [`EnvironmentId`] computation, and
//! scoped template cache metadata (`#372`).
//!
//! Recipes are read exclusively from the approved target branch and matched against
//! operator-approved profiles in trusted `sych.yaml`. Neither PR text nor a PR-modified recipe
//! can authorize execution or alter preparation steps.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::{Execution, ExecutionProfile};
use crate::{
    EnvironmentId, RepoPath, SchemaVersion, Sha256Digest, canonical_sha256, is_secret_path, sha256,
};

/// Directory under `.sych/` on the approved target branch where environment recipes live.
pub const ENVIRONMENTS_DIR: &str = ".sych/environments/";

/// Default target platform when neither the profile nor the recipe names one explicitly.
pub const DEFAULT_PLATFORM: &str = "linux/amd64";

/// Default clean template time-to-live in seconds (1 hour).
pub const DEFAULT_TEMPLATE_TTL_SECONDS: u32 = 3600;

/// Maximum declarative steps permitted in one environment recipe.
pub const MAX_RECIPE_STEPS: usize = 32;

/// Maximum disposable services permitted in one environment recipe.
pub const MAX_RECIPE_SERVICES: usize = 8;

/// Maximum dependency input files hashed into one [`EnvironmentId`].
pub const MAX_DEPENDENCY_INPUTS: usize = 64;

/// How a trial obtained its clean runtime environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EnvironmentPrepMode {
    /// Prepared from scratch on a clean host and stored as a scoped template.
    ColdPrepared,
    /// Reused an existing verified clean template with a matching [`EnvironmentId`].
    WarmReused,
}

impl EnvironmentPrepMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ColdPrepared => "COLD_PREPARED",
            Self::WarmReused => "WARM_REUSED",
        }
    }
}

/// Lifecycle state of a cached scoped environment template.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TemplateState {
    Ready,
    Invalidated,
    Expired,
}

impl TemplateState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "READY",
            Self::Invalidated => "INVALIDATED",
            Self::Expired => "EXPIRED",
        }
    }

    #[must_use]
    pub fn parse_stored(raw: &str) -> Option<Self> {
        match raw {
            "READY" => Some(Self::Ready),
            "INVALIDATED" => Some(Self::Invalidated),
            "EXPIRED" => Some(Self::Expired),
            _ => None,
        }
    }
}

/// One bounded declarative preparation step inside an approved target-branch recipe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RecipeStep {
    /// Copy a declared repository-relative file into the clean template workspace.
    CopyFile { source: RepoPath, target: RepoPath },
    /// Seed a disposable fixture file or database inside the template workspace.
    SeedFixture {
        target: RepoPath,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        schema_path: Option<RepoPath>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seed_path: Option<RepoPath>,
    },
    /// Run a literal pre-approved absolute command inside the pinned image during cold prep.
    PrepareCommand {
        executable: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        timeout_seconds: u32,
    },
}

/// One disposable backing service required by a runtime environment (for example an isolated
/// SQLite fixture store or local HTTP fixture server).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceSpec {
    pub name: String,
    /// Kind of disposable service (e.g. `sqlite`, `postgres`, `http_fixture`).
    pub kind: String,
    /// Readiness check path or probe name verified before marking the template ready.
    pub readiness_probe: String,
    #[serde(default = "default_readiness_timeout")]
    pub readiness_timeout_seconds: u32,
}

const fn default_readiness_timeout() -> u32 {
    30
}

const fn default_template_ttl() -> u32 {
    DEFAULT_TEMPLATE_TTL_SECONDS
}

/// Approved target-branch recipe describing how to prepare a clean, reusable runtime template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentRecipe {
    #[serde(default)]
    pub schema_version: SchemaVersion,
    pub name: String,
    /// Operator-approved execution profile in trusted `sych.yaml` that owns this recipe.
    pub profile_name: String,
    /// Target execution platform (e.g. `linux/amd64`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// Repository-relative dependency lockfiles or fixture inputs hashed into [`EnvironmentId`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependency_inputs: Vec<RepoPath>,
    /// Ordered declarative preparation steps executed only on a cold template build.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prepare_steps: Vec<RecipeStep>,
    /// Disposable services started and readiness-checked during environment preparation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<ServiceSpec>,
    /// Optional deterministic fixture seed folded into [`EnvironmentId`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    /// Maximum age of a cached clean template before expiry and reclamation.
    #[serde(default = "default_template_ttl")]
    pub template_ttl_seconds: u32,
}

/// Canonical identity inputs hashed into an immutable [`EnvironmentId`].
///
/// Any change to the approved recipe, pinned image digest, dependency lockfile/input digests,
/// target platform, fixture seed, or isolation resource bounds yields a distinct [`EnvironmentId`]
/// and automatically invalidates template reuse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentSpec {
    pub recipe_name: String,
    pub recipe_digest: Sha256Digest,
    pub profile_name: String,
    pub image: String,
    pub platform: String,
    pub dependency_digests: BTreeMap<String, Sha256Digest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    pub memory_mb: u32,
    pub cpu_millis: u32,
    pub pids: u32,
    pub timeout_seconds: u32,
}

impl EnvironmentSpec {
    /// Builds an [`EnvironmentSpec`] from an approved recipe, operator profile, and resolved
    /// dependency file digests.
    #[must_use]
    pub fn from_recipe(
        recipe: &EnvironmentRecipe,
        profile_name: &str,
        profile: &ExecutionProfile,
        dependency_digests: BTreeMap<String, Sha256Digest>,
    ) -> Self {
        let recipe_digest =
            canonical_sha256(recipe).unwrap_or_else(|_| sha256(recipe.name.as_bytes()));
        let platform = profile
            .platform
            .clone()
            .or_else(|| recipe.platform.clone())
            .unwrap_or_else(|| DEFAULT_PLATFORM.to_owned());
        let seed = combine_seeds(recipe.seed.as_deref(), profile.seed.as_deref());
        Self {
            recipe_name: recipe.name.clone(),
            recipe_digest,
            profile_name: profile_name.to_owned(),
            image: profile.image.clone(),
            platform,
            dependency_digests,
            seed,
            memory_mb: profile.memory_mb,
            cpu_millis: profile.cpu_millis,
            pids: profile.pids,
            timeout_seconds: profile.timeout_seconds,
        }
    }

    /// Computes the immutable content-derived [`EnvironmentId`].
    #[must_use]
    pub fn environment_id(&self) -> EnvironmentId {
        let digest = canonical_sha256(self).unwrap_or_else(|_| sha256(self.image.as_bytes()));
        EnvironmentId(digest)
    }
}

fn combine_seeds(recipe_seed: Option<&str>, profile_seed: Option<&str>) -> Option<String> {
    match (recipe_seed, profile_seed) {
        (Some(r), Some(p)) if r == p => Some(r.to_owned()),
        (Some(r), Some(p)) => Some(format!("{r}:{p}")),
        (Some(r), None) => Some(r.to_owned()),
        (None, Some(p)) => Some(p.to_owned()),
        (None, None) => None,
    }
}

/// Durable metadata describing one clean, tenant- and scope-isolated template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentTemplateRecord {
    #[serde(default)]
    pub schema_version: SchemaVersion,
    pub environment_id: EnvironmentId,
    pub tenant_id: String,
    pub access_scope: String,
    pub profile_name: String,
    pub recipe_name: String,
    pub platform: String,
    pub image: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    pub state: TemplateState,
    pub reuse_count: u64,
    pub prep_duration_ms: u64,
    pub created_at: i64,
    pub last_used_at: i64,
    pub expires_at: i64,
}

/// Why an environment recipe is refused before any preparation or dispatch happens.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RecipeValidationError {
    #[error("execution is disabled on this server")]
    ExecutionDisabled,
    #[error("invalid recipe name `{0}`: must contain only ASCII letters, digits, `_` or `-`")]
    InvalidName(String),
    #[error("recipe `{recipe}` targets profile `{profile}`, which is not an approved profile")]
    ProfileNotApproved { recipe: String, profile: String },
    #[error("recipe `{recipe}` targets profile `{recipe_profile}` instead of `{expected}`")]
    ProfileMismatch {
        recipe: String,
        recipe_profile: String,
        expected: String,
    },
    #[error("recipe `{recipe}` has invalid configuration: {detail}")]
    InvalidConfig { recipe: String, detail: String },
}

/// Validates a recipe identifier and resolves its approved target-branch path under
/// `.sych/environments/<name>.yaml`.
pub fn recipe_path(name: &str) -> Result<RepoPath, RecipeValidationError> {
    if !is_valid_recipe_name(name) {
        return Err(RecipeValidationError::InvalidName(name.to_owned()));
    }

    let raw = format!("{ENVIRONMENTS_DIR}{name}.yaml");
    raw.parse()
        .map_err(|_| RecipeValidationError::InvalidName(name.to_owned()))
}

/// Returns `true` when `name` is a non-empty safe recipe identifier.
#[must_use]
pub fn is_valid_recipe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Validates an approved target-branch recipe against the server's trusted execution policy.
pub fn validate_recipe(
    recipe: &EnvironmentRecipe,
    expected_profile: &str,
    execution: &Execution,
) -> Result<(), RecipeValidationError> {
    if !execution.enabled {
        return Err(RecipeValidationError::ExecutionDisabled);
    }

    if !is_valid_recipe_name(&recipe.name) {
        return Err(RecipeValidationError::InvalidName(recipe.name.clone()));
    }

    if recipe.profile_name != expected_profile {
        return Err(RecipeValidationError::ProfileMismatch {
            recipe: recipe.name.clone(),
            recipe_profile: recipe.profile_name.clone(),
            expected: expected_profile.to_owned(),
        });
    }

    let approved = execution
        .allowed_profiles
        .iter()
        .any(|p| p == &recipe.profile_name)
        && execution.profiles.contains_key(&recipe.profile_name);
    if !approved {
        return Err(RecipeValidationError::ProfileNotApproved {
            recipe: recipe.name.clone(),
            profile: recipe.profile_name.clone(),
        });
    }

    validate_recipe_bounds(recipe)
}

fn validate_recipe_bounds(recipe: &EnvironmentRecipe) -> Result<(), RecipeValidationError> {
    let invalid = |detail: String| RecipeValidationError::InvalidConfig {
        recipe: recipe.name.clone(),
        detail,
    };
    if recipe.template_ttl_seconds == 0 {
        return Err(invalid(
            "template_ttl_seconds must be greater than zero".into(),
        ));
    }

    if recipe.dependency_inputs.len() > MAX_DEPENDENCY_INPUTS {
        return Err(invalid(format!(
            "dependency_inputs exceeds max {MAX_DEPENDENCY_INPUTS}"
        )));
    }

    for dep in &recipe.dependency_inputs {
        if is_secret_path(dep.as_str()) {
            return Err(invalid(format!(
                "dependency input `{}` matches a secret path",
                dep.as_str()
            )));
        }
    }

    if recipe.prepare_steps.len() > MAX_RECIPE_STEPS {
        return Err(invalid(format!(
            "prepare_steps exceeds max {MAX_RECIPE_STEPS}"
        )));
    }

    for step in &recipe.prepare_steps {
        validate_step(step, &invalid)?;
    }

    if recipe.services.len() > MAX_RECIPE_SERVICES {
        return Err(invalid(format!(
            "services exceeds max {MAX_RECIPE_SERVICES}"
        )));
    }

    for svc in &recipe.services {
        if svc.name.trim().is_empty()
            || svc.kind.trim().is_empty()
            || svc.readiness_probe.trim().is_empty()
            || svc.readiness_timeout_seconds == 0
        {
            return Err(invalid(format!(
                "service `{}` requires non-empty name, kind, readiness_probe, and positive timeout",
                svc.name
            )));
        }
    }

    if recipe.seed.as_deref().is_some_and(|s| s.trim().is_empty()) {
        return Err(invalid("seed must not be blank when set".into()));
    }

    if recipe
        .platform
        .as_deref()
        .is_some_and(|p| p.trim().is_empty())
    {
        return Err(invalid("platform must not be blank when set".into()));
    }

    Ok(())
}

fn validate_step(
    step: &RecipeStep,
    invalid: &impl Fn(String) -> RecipeValidationError,
) -> Result<(), RecipeValidationError> {
    match step {
        RecipeStep::CopyFile { source, target } => {
            if is_secret_path(source.as_str()) || is_secret_path(target.as_str()) {
                return Err(invalid(
                    "copy_file step must not reference secret paths".into(),
                ));
            }
        }
        RecipeStep::SeedFixture {
            target,
            schema_path,
            seed_path,
        } => {
            if is_secret_path(target.as_str())
                || schema_path
                    .as_ref()
                    .is_some_and(|p| is_secret_path(p.as_str()))
                || seed_path
                    .as_ref()
                    .is_some_and(|p| is_secret_path(p.as_str()))
            {
                return Err(invalid(
                    "seed_fixture step must not reference secret paths".into(),
                ));
            }
        }
        RecipeStep::PrepareCommand {
            executable,
            timeout_seconds,
            ..
        } => {
            if !executable.starts_with('/') {
                return Err(invalid(format!(
                    "prepare_command executable `{executable}` must be an absolute path"
                )));
            }

            if *timeout_seconds == 0 {
                return Err(invalid(
                    "prepare_command timeout_seconds must be greater than zero".into(),
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
