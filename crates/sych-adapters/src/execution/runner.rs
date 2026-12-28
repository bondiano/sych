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
use sych_core::runtime_obs::{ObservationComparison, RuntimeArtifactKind};
use sych_core::typed_checks::{DEFAULT_BROWSER_MAX_ARTIFACT_BYTES, TypedCheckPlan, TypedCheckSpec};
use sych_core::{CiFacts, CiGap, CiManifest, CiTest, GitObjectId, SchemaVersion, SourceSide};
use tempfile::TempDir;

use super::typed_checks::browser_artifact_role;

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

/// Raw redacted artifact bytes captured during an isolated browser round (`#371`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedArtifact {
    pub side: SourceSide,
    pub round: Option<u32>,
    pub observation_id: String,
    pub name: String,
    pub kind: RuntimeArtifactKind,
    pub content_type: String,
    pub bytes: Vec<u8>,
    pub redacted: bool,
    pub storage_role: String,
}

/// Raw stdout, captured browser artifacts, and workspace summary produced by running one side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideRunOutput {
    pub stdout: String,
    pub exit: Option<String>,
    pub left_out: usize,
    pub artifacts: Vec<CapturedArtifact>,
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
        let browser_artifacts_dir = stage_side_mounts(&root, req, &mut mounts, &mut env)?;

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
        let max_artifact_bytes = req
            .profile
            .typed_checks
            .as_ref()
            .and_then(|t| t.browser.as_ref())
            .map_or(DEFAULT_BROWSER_MAX_ARTIFACT_BYTES, |b| b.max_artifact_bytes);
        let round = req.env.iter().find_map(|(k, v)| {
            (k == "SYCH_OBSERVATION_ROUND")
                .then(|| v.parse().ok())
                .flatten()
        });
        let artifacts = browser_artifacts_dir
            .as_deref()
            .map(|dir| {
                collect_docker_artifacts(dir, req.side, round, req.label, max_artifact_bytes)
            })
            .unwrap_or_default();
        Ok(SideRunOutput {
            stdout: if req.profile.report.is_some() {
                fs::read_to_string(&stdout).map_err(io)?
            } else {
                String::new()
            },
            exit,
            left_out,
            artifacts,
        })
    }
}

fn stage_side_mounts(
    root: &Path,
    req: &SideRunRequest<'_>,
    mounts: &mut Vec<Mount>,
    env: &mut Vec<(String, String)>,
) -> Result<Option<PathBuf>, String> {
    let io = |e: io::Error| e.to_string();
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

    let mut browser_artifacts_dir = None;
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
        if typed_checks
            .checks
            .iter()
            .any(|c| matches!(c, TypedCheckSpec::Browser(_)))
        {
            let art_dir = root.join("artifacts");
            fs::create_dir(&art_dir).map_err(io)?;
            env.push((
                "SYCH_BROWSER_ARTIFACTS_DIR".into(),
                art_dir.display().to_string(),
            ));
            mounts.push(Mount {
                path: art_dir.clone(),
                writable: true,
            });
            browser_artifacts_dir = Some(art_dir);
        }
    }

    Ok(browser_artifacts_dir)
}

fn collect_docker_artifacts(
    dir: &Path,
    side: SourceSide,
    round: Option<u32>,
    label: &str,
    max_bytes: usize,
) -> Vec<CapturedArtifact> {
    const MAX_FILES: usize = 16;
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten().take(MAX_FILES) {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }

        if usize::try_from(meta.len()).unwrap_or(usize::MAX) > max_bytes {
            continue;
        }

        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let (kind, content_type) = match path.extension().and_then(|e| e.to_str()) {
            Some("png") => (RuntimeArtifactKind::Screenshot, "image/png"),
            Some("zip") => (RuntimeArtifactKind::Trace, "application/zip"),
            _ => (RuntimeArtifactKind::ConsoleLog, "text/plain; charset=utf-8"),
        };
        let storage_role = browser_artifact_role(side, round, label, name);
        out.push(CapturedArtifact {
            side,
            round,
            observation_id: label.to_owned(),
            name: name.to_owned(),
            kind,
            content_type: content_type.to_owned(),
            bytes,
            redacted: true,
            storage_role,
        });
    }
    out
}

/// Everything executing one or more profiles produced: normalized CI facts (keeping head and
/// base observations strictly distinct), structured comparisons, multi-round stability decisions,
/// replayable round sequences, captured browser artifacts, and gaps for refused/failed runs.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProfileRunOutcome {
    pub facts: Vec<CiFacts>,
    pub comparisons: Vec<ObservationComparison>,
    pub decisions: Vec<RuntimeDecision>,
    pub sequences: Vec<SavedRoundSequence>,
    pub browser_artifacts: Vec<CapturedArtifact>,
    pub gaps: Vec<CiGap>,
}

/// Head outcomes whose status on the diff base was different, by suite and name.
pub(super) fn differs(base: &[CiTest], head: &[CiTest]) -> Vec<String> {
    head.iter()
        .filter_map(|h| {
            let b = base
                .iter()
                .find(|b| b.suite == h.suite && b.name == h.name)?;
            (b.status != h.status).then(|| {
                format!(
                    "BASE_DIFFERS: {}/{} is {:?} on the diff base and {:?} on the head",
                    h.suite, h.name, b.status, h.status
                )
            })
        })
        .collect()
}

/// Builds the synthetic [`CiManifest`] attached to one isolated profile run side.
pub(super) fn side_manifest(
    snapshot: &LocalSnapshot,
    profile: &ExecutionProfile,
    argv: &[String],
    label: &str,
    side: SourceSide,
    round: Option<u32>,
) -> CiManifest {
    let suffix = round.map_or_else(String::new, |r| format!(":r{r}"));
    let (job, tested_oid) = match side {
        SourceSide::Head => (
            format!("execution:{label}{suffix}"),
            snapshot.snapshot.head.hex().to_owned(),
        ),
        SourceSide::DiffBase => (
            format!("execution:{label}:diff_base{suffix}"),
            snapshot.snapshot.diff_base.hex().to_owned(),
        ),
        SourceSide::TargetTip => (
            format!("execution:{label}:target_tip{suffix}"),
            snapshot.snapshot.target_tip.hex().to_owned(),
        ),
    };
    CiManifest {
        schema_version: SchemaVersion,
        job,
        tested_oid,
        toolchain: profile.image.clone(),
        target: "docker".into(),
        features: Vec::new(),
        command: Some(argv.join(" ")),
        config_sha256: None,
        environment: Some("isolated-docker".into()),
        job_url: None,
        target_tip_oid: None,
    }
}

/// Runs a profile without a structured report format on `HEAD` and records any dispatch/exec gap.
#[expect(clippy::too_many_arguments, reason = "internal side-run helper")]
pub(super) fn run_unreported(
    snapshot: &LocalSnapshot,
    name: &str,
    profile: &ExecutionProfile,
    argv: &[String],
    label: &str,
    spec: Option<&FocusedTestSpec>,
    typed_checks: Option<&TypedCheckPlan>,
    runner: &dyn IsolatedRunner,
    cancel: Option<&AtomicBool>,
    out: &mut ProfileRunOutcome,
) {
    let req = SideRunRequest {
        snapshot,
        profile_name: name,
        profile,
        argv,
        label,
        side: SourceSide::Head,
        commit_oid: &snapshot.snapshot.head,
        env: &[],
        spec,
        typed_checks,
        cancel,
    };
    if let Err(e) = runner.run_side(&req) {
        let code =
            super::dispatch::classify_dispatch_gap(&e).map_or("EXECUTION_FAILED", |c| c.as_str());
        out.gaps.push(CiGap {
            report: format!("execution:{label}"),
            code: code.into(),
            detail: e,
        });
    }
}
