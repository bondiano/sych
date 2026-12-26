//! Running repository tooling (dependency installers) in a sandbox, and analysis tools
//! (language servers, linters) without network where `bwrap` can make a network namespace.
//!
//! Every mount keeps its host path inside the sandbox. bwrap sees the host root read-only
//! with the home directory, `/tmp`, `/root`, `/run/user` and `/run/secrets` replaced by
//! empty tmpfs, so credentials there are invisible; only the listed mounts come back. The
//! environment is cleared to the variables a toolchain needs to find itself.

use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command, ExitStatus, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sych_core::config::SandboxBackend;
use thiserror::Error;

/// Passed through so a dynamically linked tool finds its loader (nix-ld) and locale.
const PASSED_ENV: &[&str] = &["PATH", "LANG", "NIX_LD", "NIX_LD_LIBRARY_PATH"];
const HIDDEN: &[&str] = &["/tmp", "/root", "/run/user", "/run/secrets"];
const TAIL_BYTES: u64 = 4096;
const POLL: Duration = Duration::from_millis(200);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Mount {
    pub path: PathBuf,
    pub writable: bool,
}

pub struct Job<'a> {
    pub program: &'a Path,
    pub args: Vec<String>,
    pub cwd: &'a Path,
    pub mounts: Vec<Mount>,
    pub env: Vec<(String, String)>,
    pub timeout: Duration,
}

/// Limits for repository code run as a targeted check: no network, bounded memory, CPU and
/// processes. Installers keep the network they need and run without them.
pub struct Isolation {
    pub memory_mb: u32,
    pub cpu_millis: u32,
    pub pids: u32,
}

/// The limitation of facts from a tool that ran with the host network.
pub const NOT_ISOLATED: &str =
    "NOT_ISOLATED: ran with the host network; bwrap cannot make a network namespace here";

/// `bwrap` by absolute path, when it can make a network namespace here; probed once. A tool run
/// with an empty `PATH` could not find it by name.
fn offline_bwrap() -> Option<&'static Path> {
    static BWRAP: OnceLock<Option<PathBuf>> = OnceLock::new();
    BWRAP
        .get_or_init(|| {
            let bwrap = env::split_paths(&env::var_os("PATH")?)
                .map(|dir| dir.join("bwrap"))
                .find(|p| p.is_file())?;
            let works = Command::new(&bwrap)
                .args([
                    "--unshare-net",
                    "--die-with-parent",
                    "--dev-bind",
                    "/",
                    "/",
                    "--",
                    "true",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            works.then_some(bwrap)
        })
        .as_deref()
}

/// Whether analysis tools run without network here.
pub fn isolated() -> bool {
    offline_bwrap().is_some()
}

/// A command for `program` with no network when [`isolated`], else as is: a parser bug or a
/// config that names a URL then reaches nothing. The file system stays the host's, so the tool
/// finds its toolchain and caches as before. Arguments, environment and directory are the
/// caller's.
pub fn offline(program: &Path) -> Command {
    match offline_bwrap() {
        Some(bwrap) => {
            let mut cmd = Command::new(bwrap);
            cmd.args([
                "--unshare-net",
                "--die-with-parent",
                "--dev-bind",
                "/",
                "/",
                "--",
            ])
            .arg(program);
            cmd
        }
        None => Command::new(program),
    }
}

pub fn name(backend: SandboxBackend) -> &'static str {
    match backend {
        SandboxBackend::Bwrap => "bwrap",
        SandboxBackend::Docker => "docker",
    }
}

fn env_of(job: &Job<'_>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = PASSED_ENV
        .iter()
        .filter_map(|k| env::var(k).ok().map(|v| ((*k).to_owned(), v)))
        .collect();
    out.push(("HOME".into(), "/tmp".into()));
    out.push(("TMPDIR".into(), "/tmp".into()));
    out.extend(job.env.iter().cloned());
    out
}

fn bwrap(job: &Job<'_>) -> Command {
    let mut cmd = Command::new("bwrap");
    cmd.args([
        "--die-with-parent",
        "--new-session",
        "--unshare-all",
        "--share-net",
    ]);
    cmd.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
    let home = env::var_os("HOME").map(PathBuf::from);
    for hidden in HIDDEN.iter().map(PathBuf::from).chain(home) {
        if hidden.is_dir() {
            cmd.arg("--tmpfs").arg(&hidden);
        }
    }
    for m in &job.mounts {
        cmd.arg(if m.writable { "--bind" } else { "--ro-bind" })
            .arg(&m.path)
            .arg(&m.path);
    }
    cmd.arg("--chdir").arg(job.cwd).arg("--clearenv");
    for (k, v) in env_of(job) {
        cmd.args(["--setenv", &k, &v]);
    }
    cmd.arg("--").arg(job.program).args(&job.args);
    cmd
}

/// A container name unique to this job, so the container can be removed by it.
fn container_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "sych-{}-{nanos}-{}",
        process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn docker(job: &Job<'_>, image: &str, container: &str, isolation: Option<&Isolation>) -> Command {
    let mut cmd = Command::new("docker");
    cmd.args(["run", "--rm", "--name", container]);
    let network = if isolation.is_some() {
        "none"
    } else {
        "bridge"
    };
    cmd.args(["--network", network, "--cap-drop", "ALL"]);
    if let Some(i) = isolation {
        cmd.arg(format!("--memory={}m", i.memory_mb))
            .arg(format!(
                "--cpus={}.{:03}",
                i.cpu_millis / 1000,
                i.cpu_millis % 1000
            ))
            .arg(format!("--pids-limit={}", i.pids));
    }

    cmd.args([
        "--security-opt",
        "no-new-privileges",
        "--read-only",
        "--tmpfs",
        "/tmp:exec",
    ]);
    if let Ok(meta) = fs::metadata(job.cwd) {
        cmd.args(["--user", &format!("{}:{}", meta.uid(), meta.gid())]);
    }

    for m in &job.mounts {
        let mode = if m.writable { "rw" } else { "ro" };
        cmd.arg("-v")
            .arg(format!("{0}:{0}:{mode}", m.path.display()));
    }
    cmd.arg("-w").arg(job.cwd);
    for (k, v) in env_of(job)
        .into_iter()
        .filter(|(k, _)| !k.starts_with("NIX_LD") && k != "PATH")
    {
        cmd.arg("-e").arg(format!("{k}={v}"));
    }
    cmd.arg(image).arg(job.program).args(&job.args);
    cmd
}

/// Whether the Docker CLI can talk to a running daemon right now.
pub fn docker_daemon_reachable() -> bool {
    Command::new("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Whether `backend` can start a trivial command here.
pub fn available(backend: SandboxBackend, image: Option<&str>) -> bool {
    let mut probe = match backend {
        SandboxBackend::Bwrap => {
            let mut cmd = Command::new("bwrap");
            cmd.args([
                "--ro-bind",
                "/",
                "/",
                "--unshare-all",
                "--",
                "/bin/sh",
                "-c",
                "true",
            ]);
            cmd
        }
        SandboxBackend::Docker => {
            let Some(image) = image else {
                return false;
            };
            let mut cmd = Command::new("docker");
            cmd.args(["image", "inspect", "--format", "{{.Id}}", image]);
            cmd
        }
    };
    let ok = probe
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    // A missing image is pulled once; a failed pull means the backend is unavailable.
    ok || (backend == SandboxBackend::Docker
        && image.is_some_and(|i| {
            Command::new("docker")
                .args(["pull", "-q", i])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        }))
}

fn tail(mut file: File) -> String {
    let len = file.seek(SeekFrom::End(0)).unwrap_or(0);
    let _ = file.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)));
    let mut text = String::new();
    let _ = file.read_to_string(&mut text);
    text.trim().to_owned()
}

#[derive(Debug, Error)]
pub enum SandboxError {
    #[error("the docker backend needs an image")]
    NoImage,
    #[error("cannot start {backend}: {source}")]
    Spawn {
        backend: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("{program} exited with {status}: {output}")]
    Exited {
        program: String,
        status: ExitStatus,
        /// Tail of the combined output.
        output: String,
    },
    #[error("{program} timed out after {timeout:?}")]
    TimedOut { program: String, timeout: Duration },
    #[error("{program} cancelled")]
    Cancelled { program: String },
    #[error("sandbox io: {0}")]
    Io(#[from] io::Error),
}

/// Runs the job to completion or until its timeout.
#[tracing::instrument(level = "debug", skip_all, fields(backend = name(backend), program = %job.program.display()))]
pub fn run(
    backend: SandboxBackend,
    image: Option<&str>,
    job: &Job<'_>,
) -> Result<(), SandboxError> {
    let (cmd, container) = match backend {
        SandboxBackend::Bwrap => (bwrap(job), None),
        SandboxBackend::Docker => {
            let container = container_name();
            let image = image.ok_or(SandboxError::NoImage)?;
            (docker(job, image, &container, None), Some(container))
        }
    };
    execute(cmd, container.as_deref(), backend, job, None, None)
}

/// Runs repository code in docker without network and within `isolation`; its stdout goes
/// to `stdout` whole (a report), stderr is only kept as the failure tail.
#[tracing::instrument(level = "debug", skip_all, fields(program = %job.program.display()))]
pub fn run_isolated(
    image: &str,
    job: &Job<'_>,
    isolation: &Isolation,
    stdout: &Path,
) -> Result<(), SandboxError> {
    run_isolated_cancellable(image, job, isolation, stdout, None)
}

/// Like [`run_isolated`], checking `cancel` before spawn and on every poll tick; on
/// cancellation kills the child, awaits exit, and removes the container before returning.
#[tracing::instrument(level = "debug", skip_all, fields(program = %job.program.display()))]
pub fn run_isolated_cancellable(
    image: &str,
    job: &Job<'_>,
    isolation: &Isolation,
    stdout: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<(), SandboxError> {
    let program = job.program.display().to_string();
    if is_cancelled(cancel) {
        return Err(SandboxError::Cancelled { program });
    }

    let container = container_name();
    let cmd = docker(job, image, &container, Some(isolation));
    execute(
        cmd,
        Some(&container),
        SandboxBackend::Docker,
        job,
        Some(stdout),
        cancel,
    )
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::SeqCst))
}

enum WaitOutcome {
    Exited(ExitStatus),
    TimedOut,
    Cancelled,
}

fn execute(
    mut cmd: Command,
    container: Option<&str>,
    backend: SandboxBackend,
    job: &Job<'_>,
    stdout: Option<&Path>,
    cancel: Option<&AtomicBool>,
) -> Result<(), SandboxError> {
    let program = job.program.display().to_string();
    if is_cancelled(cancel) {
        return Err(SandboxError::Cancelled { program });
    }

    let log = tempfile::tempfile()?;
    let out = match stdout {
        Some(path) => File::create(path)?,
        None => log.try_clone()?,
    };
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(log.try_clone()?))
        .spawn()
        .map_err(|source| SandboxError::Spawn {
            backend: name(backend),
            source,
        })?;
    let started = Instant::now();
    match wait(&mut child, job.timeout, cancel) {
        Ok(WaitOutcome::Exited(status)) if status.success() => {
            tracing::debug!(elapsed = ?started.elapsed(), "sandbox job finished");
            Ok(())
        }
        Ok(WaitOutcome::Exited(status)) => Err(SandboxError::Exited {
            program,
            status,
            output: tail(log),
        }),
        unfinished => {
            let _ = child.kill();
            let _ = child.wait();
            // Killing the `docker run` client leaves its container running.
            if let Some(container) = &container {
                remove_container(container);
            }

            Err(match unfinished {
                Err(e) => SandboxError::Io(e),
                Ok(WaitOutcome::Cancelled) => SandboxError::Cancelled { program },
                Ok(WaitOutcome::TimedOut | WaitOutcome::Exited(_)) => SandboxError::TimedOut {
                    program,
                    timeout: job.timeout,
                },
            })
        }
    }
}

/// Polls `child` until it exits, `cancel` flips, or `timeout` passes.
fn wait(
    child: &mut Child,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> io::Result<WaitOutcome> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(WaitOutcome::Exited(status));
        }

        if is_cancelled(cancel) {
            return Ok(WaitOutcome::Cancelled);
        }

        if started.elapsed() >= timeout {
            return Ok(WaitOutcome::TimedOut);
        }

        thread::sleep(POLL);
    }
}

/// `docker rm -f`, waited for at most [`CLEANUP_TIMEOUT`].
fn remove_container(container: &str) {
    let removed = Command::new("docker")
        .args(["rm", "-f", container])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .and_then(|mut rm| {
            let outcome = wait(&mut rm, CLEANUP_TIMEOUT, None)?;
            if !matches!(outcome, WaitOutcome::Exited(_)) {
                let _ = rm.kill();
                let _ = rm.wait();
            }

            Ok(outcome)
        });
    if !matches!(removed, Ok(WaitOutcome::Exited(status)) if status.success()) {
        tracing::warn!(
            container,
            "cannot remove the container of a stopped sandbox job"
        );
    }
}

#[cfg(test)]
mod tests;
