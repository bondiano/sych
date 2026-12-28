//! Remote worker dispatch adapter implementing [`IsolatedRunner`] (`#372`).
//!
//! Keeps the exact same authorization, redaction, and comparison contracts as local
//! [`super::runner::DockerRunner`] while dispatching bounded secret-free assignments to an
//! isolated worker pool. When disabled, callers continue using [`super::runner::DockerRunner`]
//! directly with zero change.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use sych_core::config::Execution;
use sych_core::runtime_dispatch::{
    AssignmentPayload, AssignmentResources, AssignmentResultEnvelope, DispatchGapCode,
    assert_no_control_plane_secrets, redact_result_envelope,
};
use sych_core::runtime_env::DEFAULT_PLATFORM;
use sych_core::{
    EnvironmentId, GitObjectId, Redactor, Sha256Digest, SourceSide, canonical_sha256, sha256,
};

use super::env_prepare::{ENV_SETUP_FAILED_PREFIX, load_approved_recipe, resolve_environment_spec};
use super::runner::{CANCELLED_PREFIX, IsolatedRunner, SideRunOutput, SideRunRequest};

/// Prefix returned when base and head environments have incompatible [`EnvironmentId`]s.
pub const ENVIRONMENT_INCOMPATIBLE_PREFIX: &str = "ENVIRONMENT_INCOMPATIBLE:";
/// Prefix returned when no matching worker capacity or tenant quota is available.
pub const CAPACITY_UNAVAILABLE_PREFIX: &str = "REMOTE_CAPACITY_UNAVAILABLE:";
/// Prefix returned when a dispatched assignment exceeds its deadline or attempt limit.
pub const ASSIGNMENT_TIMED_OUT_PREFIX: &str = "ASSIGNMENT_TIMED_OUT:";
/// Prefix returned when worker-submitted evidence fails assignment acceptance validation.
pub const EVIDENCE_REJECTED_PREFIX: &str = "ASSIGNMENT_EVIDENCE_REJECTED:";

/// Typed failure returned by [`AssignmentDispatcher::dispatch_side`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchError {
    CapacityUnavailable(String),
    SetupFailed(String),
    IncompatibleEnvironment(String),
    TimedOut(String),
    Cancelled(String),
    EvidenceRejected(String),
    ExecutionFailed(String),
}

impl DispatchError {
    /// Formats `self` with its deterministic gap prefix for [`IsolatedRunner::run_side`].
    #[must_use]
    pub fn to_prefixed_string(&self) -> String {
        match self {
            Self::CapacityUnavailable(d) => format!("{CAPACITY_UNAVAILABLE_PREFIX} {d}"),
            Self::SetupFailed(d) => format!("{ENV_SETUP_FAILED_PREFIX} {d}"),
            Self::IncompatibleEnvironment(d) => format!("{ENVIRONMENT_INCOMPATIBLE_PREFIX} {d}"),
            Self::TimedOut(d) => format!("{ASSIGNMENT_TIMED_OUT_PREFIX} {d}"),
            Self::Cancelled(d) => format!("{CANCELLED_PREFIX} {d}"),
            Self::EvidenceRejected(d) => format!("{EVIDENCE_REJECTED_PREFIX} {d}"),
            Self::ExecutionFailed(d) => d.clone(),
        }
    }
}

/// Bounded dispatch request handed to [`AssignmentDispatcher`].
pub struct DispatchRequest<'a> {
    pub payload: AssignmentPayload,
    pub side: SourceSide,
    pub commit_oid: &'a GitObjectId,
    pub scenario_id: &'a str,
    pub profile_name: &'a str,
    pub platform: &'a str,
    pub environment_id: EnvironmentId,
    pub input_digest: Sha256Digest,
    pub seed: Option<&'a str>,
    pub cancel: Option<&'a AtomicBool>,
}

/// Control-plane transport seam that enqueues a bounded assignment, waits for a validated
/// worker result or terminal failure, and enforces cancellation and deadlines.
pub trait AssignmentDispatcher: Send + Sync {
    fn dispatch_side(
        &self,
        req: &DispatchRequest<'_>,
    ) -> Result<AssignmentResultEnvelope, DispatchError>;
}

/// [`IsolatedRunner`] backed by an [`AssignmentDispatcher`] to an isolated worker pool.
pub struct DispatchedRunner {
    dispatcher: Arc<dyn AssignmentDispatcher>,
    execution: Execution,
    redactor: Redactor,
    fallback_local: Option<Arc<dyn IsolatedRunner>>,
}

impl DispatchedRunner {
    #[must_use]
    pub fn new(
        dispatcher: Arc<dyn AssignmentDispatcher>,
        execution: Execution,
        redactor: Redactor,
        fallback_local: Option<Arc<dyn IsolatedRunner>>,
    ) -> Self {
        Self {
            dispatcher,
            execution,
            redactor,
            fallback_local,
        }
    }
}

impl IsolatedRunner for DispatchedRunner {
    fn run_side(&self, req: &SideRunRequest<'_>) -> Result<SideRunOutput, String> {
        let (environment_id, platform, seed, recipe_name) =
            resolve_dispatch_environment(&self.execution, req)?;
        let input_digest = env_digest_value(req.env, "SYCH_OBSERVATION_INPUT_DIGEST")
            .unwrap_or_else(|| {
                canonical_sha256(&(
                    req.profile_name,
                    req.argv,
                    req.label,
                    req.spec,
                    req.typed_checks,
                ))
                .unwrap_or_else(|_| sha256(req.label.as_bytes()))
            });
        let payload = AssignmentPayload {
            profile_name: req.profile_name.to_owned(),
            image: req.profile.image.clone(),
            argv: req.argv.to_vec(),
            label: req.label.to_owned(),
            side: req.side,
            commit_oid: req.commit_oid.clone(),
            scenario_id: req.label.to_owned(),
            environment_id: environment_id.clone(),
            input_digest: input_digest.clone(),
            platform: platform.clone(),
            recipe_name,
            seed: seed.clone(),
            env: req.env.to_vec(),
            resources: AssignmentResources {
                memory_mb: req.profile.memory_mb,
                cpu_millis: req.profile.cpu_millis,
                pids: req.profile.pids,
                timeout_seconds: req.profile.timeout_seconds,
            },
            spec: req.spec.cloned(),
            typed_checks: req.typed_checks.cloned(),
        };

        assert_no_control_plane_secrets(&payload, &self.redactor)
            .map_err(|e| format!("{EVIDENCE_REJECTED_PREFIX} {e}"))?;

        let dispatch_req = DispatchRequest {
            payload,
            side: req.side,
            commit_oid: req.commit_oid,
            scenario_id: req.label,
            profile_name: req.profile_name,
            platform: &platform,
            environment_id: environment_id.clone(),
            input_digest: input_digest.clone(),
            seed: seed.as_deref(),
            cancel: req.cancel,
        };

        let envelope = match self.dispatcher.dispatch_side(&dispatch_req) {
            Ok(env) => env,
            Err(DispatchError::CapacityUnavailable(_)) if self.fallback_local.is_some() => {
                if let Some(local) = &self.fallback_local {
                    return local.run_side(req);
                }

                unreachable!("guarded by is_some")
            }
            Err(err) => return Err(err.to_prefixed_string()),
        };

        // Defense-in-depth verification on the returned envelope before handing evidence to
        // report parsing and comparison.
        if envelope.environment_id != environment_id
            || envelope.commit_oid != *req.commit_oid
            || envelope.side != req.side
            || envelope.profile_name != req.profile_name
            || envelope.scenario_id != req.label
            || envelope.input_digest != input_digest
        {
            return Err(format!(
                "{EVIDENCE_REJECTED_PREFIX} returned evidence envelope identity does not match dispatched assignment"
            ));
        }

        let clean = redact_result_envelope(envelope, &self.redactor);
        Ok(SideRunOutput {
            stdout: clean.stdout,
            exit: clean.exit,
            left_out: clean.left_out,
            artifacts: Vec::new(),
        })
    }
}

fn resolve_dispatch_environment(
    execution: &Execution,
    req: &SideRunRequest<'_>,
) -> Result<(EnvironmentId, String, Option<String>, Option<String>), String> {
    if let Some(recipe_name) = req.profile.environment_recipe.as_deref() {
        let recipe = load_approved_recipe(req.snapshot, recipe_name, req.profile_name, execution)?;
        let spec = resolve_environment_spec(
            req.snapshot,
            req.side,
            &recipe,
            req.profile_name,
            req.profile,
        )?;
        let env_id = spec.environment_id();
        return Ok((env_id, spec.platform, spec.seed, Some(recipe.name)));
    }

    let env_digest =
        env_digest_value(req.env, "SYCH_OBSERVATION_ENV_DIGEST").unwrap_or_else(|| {
            canonical_sha256(&(
                &req.profile.image,
                req.profile.memory_mb,
                req.profile.cpu_millis,
                req.profile.pids,
                req.profile.timeout_seconds,
                "isolated-docker",
                &req.profile.seed,
                &req.profile.typed_checks,
            ))
            .unwrap_or_else(|_| sha256(req.profile.image.as_bytes()))
        });
    let platform = req
        .profile
        .platform
        .clone()
        .unwrap_or_else(|| DEFAULT_PLATFORM.to_owned());
    Ok((
        EnvironmentId(env_digest),
        platform,
        req.profile.seed.clone(),
        None,
    ))
}

fn env_digest_value(env: &[(String, String)], key: &str) -> Option<Sha256Digest> {
    env.iter()
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| v.parse().ok())
}

/// Maps a runner execution error prefix to its explicit [`DispatchGapCode`] when one applies.
#[must_use]
pub fn classify_dispatch_gap(detail: &str) -> Option<DispatchGapCode> {
    if detail.starts_with(ENVIRONMENT_INCOMPATIBLE_PREFIX) {
        Some(DispatchGapCode::EnvironmentIncompatible)
    } else if detail.starts_with(CAPACITY_UNAVAILABLE_PREFIX) {
        Some(DispatchGapCode::RemoteCapacityUnavailable)
    } else if detail.starts_with(ENV_SETUP_FAILED_PREFIX) {
        Some(DispatchGapCode::EnvironmentSetupFailed)
    } else if detail.starts_with(ASSIGNMENT_TIMED_OUT_PREFIX) {
        Some(DispatchGapCode::AssignmentTimedOut)
    } else if detail.starts_with(EVIDENCE_REJECTED_PREFIX) {
        Some(DispatchGapCode::AssignmentEvidenceRejected)
    } else if detail.starts_with(CANCELLED_PREFIX) {
        Some(DispatchGapCode::AssignmentCancelled)
    } else {
        None
    }
}
