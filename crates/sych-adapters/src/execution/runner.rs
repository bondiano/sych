//! Isolated side execution seam, fresh-workspace materialization, and the sole production
//! [`DockerRunner`] backend.

use std::fmt::Display;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use sych_core::config::ExecutionProfile;
use sych_core::invariants::FocusedTestSpec;
use sych_core::runtime_decision::{RuntimeDecision, SavedRoundSequence};
use sych_core::runtime_obs::ObservationComparison;
use sych_core::typed_checks::TypedCheckPlan;
use sych_core::{CiFacts, CiGap, GitObjectId, SourceSide};
use tempfile::TempDir;

use crate::git::LocalSnapshot;
use crate::sandbox::{self, Isolation, Job, Mount, SandboxError};

/// Largest single file written into the check's workspace.
pub(super) const MAX_BLOB_BYTES: u64 = 8 << 20;

/// Prefix returned by [`IsolatedRunner::run_side`] when cooperative cancellation stops a round.
pub const CANCELLED_PREFIX: &str = "CANCELLED:";
/// Prefix returned by [`IsolatedRunner::run_side`] when clean-seed workspace reset fails.
pub const RESET_FAILED_PREFIX: &str = "RESET_FAILED:";

/// Materializes `side` of `snapshot` into a brand-new temporary directory so writes from one
/// round can never leak into a subsequent round.
///
/// # Errors
/// Returns a human-readable error prefixed with [`RESET_FAILED_PREFIX`] when workspace creation
/// or materialization fails.
pub fn materialize_fresh_workspace(
    snapshot: &LocalSnapshot,
    side: SourceSide,
) -> Result<(TempDir, PathBuf, PathBuf, usize), String> {
    let reset_err = |e: &dyn Display| format!("{RESET_FAILED_PREFIX} {e}");
    let dir = tempfile::tempdir().map_err(|e| reset_err(&e))?;
    let root = dir.path().canonicalize().map_err(|e| reset_err(&e))?;
    let workspace = root.join("src");
    fs::create_dir(&workspace).map_err(|e| reset_err(&e))?;
    let written = snapshot
        .materialize(side, &workspace, MAX_BLOB_BYTES)
        .map_err(|e| reset_err(&e))?;
    let left_out = written.skipped.len() + written.tool_configs.len() + written.over_budget;
    Ok((dir, root, workspace, left_out))
}

/// Inputs passed to [`IsolatedRunner::run_side`] for one side (`DiffBase` or `Head`).
pub struct SideRunRequest<'a> {
    pub snapshot: &'a LocalSnapshot,
    pub profile_name: &'a str,
    pub profile: &'a ExecutionProfile,
    pub argv: &'a [String],
    pub label: &'a str,
    pub side: SourceSide,
    pub commit_oid: &'a GitObjectId,
    pub env: &'a [(String, String)],
    pub spec: Option<&'a FocusedTestSpec>,
    pub typed_checks: Option<&'a TypedCheckPlan>,
    pub cancel: Option<&'a AtomicBool>,
}

/// Raw stdout and workspace summary produced by running one side of a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideRunOutput {
    pub stdout: String,
    pub exit: Option<String>,
    pub left_out: usize,
}

/// Execution seam for running an approved profile on one materialized side.
///
/// Production code always uses [`DockerRunner`]; integration tests may inject a deterministic
/// fake implementation to test orchestration, parsing, and comparison without a Docker daemon.
pub trait IsolatedRunner: Send + Sync {
    /// Runs `req` on the requested side in a fresh workspace.
    ///
    /// # Errors
    /// Returns a human-readable detail string when the runner fails to start or finish.
    fn run_side(&self, req: &SideRunRequest<'_>) -> Result<SideRunOutput, String>;
}

/// Production backend: materializes the requested side into a fresh workspace and runs the
/// profile inside a networkless, resource-bounded Docker container.
#[derive(Debug, Default, Clone, Copy)]
pub struct DockerRunner;

impl IsolatedRunner for DockerRunner {
    fn run_side(&self, req: &SideRunRequest<'_>) -> Result<SideRunOutput, String> {
        let io = |e: io::Error| e.to_string();
        let (_dir, root, workspace, left_out) =
            materialize_fresh_workspace(req.snapshot, req.side)?;
        let stdout = root.join("stdout");
        let (program, rest) = req
            .argv
            .split_first()
            .expect("argv starts with the executable");
        let mut mounts = vec![Mount {
            path: workspace.clone(),
            writable: true,
        }];
        let mut env = req.env.to_vec();
        if let Some(spec) = req.spec {
            let spec_path = root.join("sych-focused-test.json");
            let body = serde_json::to_vec_pretty(spec).map_err(|e| e.to_string())?;
            fs::write(&spec_path, body).map_err(io)?;
            env.push((
                "SYCH_FOCUSED_TEST_SPEC".into(),
                spec_path.display().to_string(),
            ));
            mounts.push(Mount {
                path: spec_path,
                writable: false,
            });
        }

        if let Some(typed_checks) = req.typed_checks {
            let typed_path = root.join("sych-typed-checks.json");
            let body = serde_json::to_vec_pretty(typed_checks).map_err(|e| e.to_string())?;
            fs::write(&typed_path, body).map_err(io)?;
            env.push((
                "SYCH_TYPED_CHECKS_SPEC".into(),
                typed_path.display().to_string(),
            ));
            mounts.push(Mount {
                path: typed_path,
                writable: false,
            });
        }

        let job = Job {
            program: Path::new(program),
            args: rest.to_vec(),
            cwd: &workspace,
            mounts,
            env,
            timeout: Duration::from_secs(req.profile.timeout_seconds.into()),
        };
        let isolation = Isolation {
            memory_mb: req.profile.memory_mb,
            cpu_millis: req.profile.cpu_millis,
            pids: req.profile.pids,
        };
        let exit = match sandbox::run_isolated_cancellable(
            &req.profile.image,
            &job,
            &isolation,
            &stdout,
            req.cancel,
        ) {
            Ok(()) => None,
            Err(SandboxError::Cancelled { program }) => {
                return Err(format!("{CANCELLED_PREFIX} {program} cancelled"));
            }
            Err(SandboxError::Exited { status, output, .. })
                if matches!(status.code(), Some(125..=127)) =>
            {
                return Err(format!(
                    "docker failed to run {} ({status}): {output}",
                    req.label
                ));
            }
            Err(SandboxError::Exited { status, output, .. })
                if fs::metadata(&stdout).is_ok_and(|m| m.len() == 0)
                    && !sandbox::docker_daemon_reachable() =>
            {
                return Err(format!(
                    "docker daemon unavailable for {} ({status}): {output}",
                    req.label
                ));
            }
            Err(SandboxError::Exited { status, .. }) => {
                Some(format!("{} exited with {status}", req.label))
            }
            Err(e) => return Err(e.to_string()),
        };
        Ok(SideRunOutput {
            stdout: if req.profile.report.is_some() {
                fs::read_to_string(&stdout).map_err(io)?
            } else {
                String::new()
            },
            exit,
            left_out,
        })
    }
}

/// Everything executing one or more profiles produced: normalized CI facts (keeping head and
/// base observations strictly distinct), structured comparisons, multi-round stability decisions,
/// replayable round sequences, and gaps for refused/failed runs.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProfileRunOutcome {
    pub facts: Vec<CiFacts>,
    pub comparisons: Vec<ObservationComparison>,
    pub decisions: Vec<RuntimeDecision>,
    pub sequences: Vec<SavedRoundSequence>,
    pub gaps: Vec<CiGap>,
}
