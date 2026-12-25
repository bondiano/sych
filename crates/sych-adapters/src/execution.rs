//! Targeted checks. Every allowed profile runs on the pinned head,
//! materialized into a fresh workspace, in docker with no network, bounded memory, CPU and
//! processes, and no secrets in its environment or mounts. Its stdout is imported as a CI
//! report bound to the head; a refusal or a failure to run is a gap, never a passed check.
//! With `compare_base` it also runs on the diff base, which only labels head outcomes.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use sych_core::config::{CheckRequest, Execution, ExecutionProfile};
use sych_core::invariants::FocusedTestSpec;
use sych_core::{CiFacts, CiGap, CiManifest, CiTest, SchemaVersion, SourceSide};

use crate::ci;
use crate::git::LocalSnapshot;
use crate::sandbox::{self, Isolation, Job, Mount, SandboxError};

#[cfg(test)]
mod tests;

/// Largest single file written into the check's workspace.
const MAX_BLOB_BYTES: u64 = 8 << 20;

/// Facts of the profiles that ran and gaps of those that did not. Without requested `checks`
/// every allowed profile runs with no parameters; with them, only the requested ones run.
pub fn run_profiles(
    snapshot: &LocalSnapshot,
    execution: &Execution,
    checks: &[CheckRequest],
) -> (Vec<CiFacts>, Vec<CiGap>) {
    let (mut facts, mut gaps) = (Vec::new(), Vec::new());
    for check in &selected(execution, checks) {
        match run_one(snapshot, execution, check) {
            Ok(Some(f)) => facts.push(f),
            Ok(None) => {}
            Err(gap) => gaps.push(gap),
        }
    }
    (facts, gaps)
}

/// A gap for each check a fork's head would run: its code never runs, and the review says so.
pub fn refused_for_fork(execution: &Execution, checks: &[CheckRequest]) -> Vec<CiGap> {
    selected(execution, checks)
        .iter()
        .map(|check| CiGap {
            report: format!("execution:{}", check.label()),
            code: "EXECUTION_REFUSED".into(),
            detail: "the head is from a fork; its code does not run".into(),
        })
        .collect()
}

/// The requested checks, else every allowed profile with no parameters. A requested check on a
/// disabled server stays, so `run_one` refuses it and the request leaves a gap.
pub fn selected_checks(execution: &Execution, checks: &[CheckRequest]) -> Vec<CheckRequest> {
    selected(execution, checks)
}

fn selected(execution: &Execution, checks: &[CheckRequest]) -> Vec<CheckRequest> {
    if !checks.is_empty() {
        return checks.to_vec();
    }

    if !execution.enabled {
        return Vec::new();
    }

    execution
        .allowed_profiles
        .iter()
        .map(|p| CheckRequest {
            profile: p.clone(),
            params: BTreeMap::new(),
        })
        .collect()
}

/// What one run of a profile on one side left behind.
struct Ran {
    stdout: String,
    exit: Option<String>,
    left_out: usize,
}

/// Opt-in isolated invariant verification: enforces the exact same authorization and Docker
/// isolation boundary as [`run_profiles`]. Refuses immediately on forks, when server execution
/// is disabled, or when `profile_name` is not an admin-approved profile. Passes `spec` strictly
/// as a read-only JSON file (`SYCH_FOCUSED_TEST_SPEC`), never as a shell command.
pub fn run_focused_invariant_check(
    snapshot: &LocalSnapshot,
    execution: &Execution,
    fork: bool,
    profile_name: &str,
    spec: &FocusedTestSpec,
) -> Result<Option<CiFacts>, CiGap> {
    let report = format!("execution:{profile_name}:invariant:{}", spec.name);
    if fork {
        return Err(CiGap {
            report,
            code: "EXECUTION_REFUSED".into(),
            detail: "the head is from a fork; its code does not run".into(),
        });
    }

    if !execution.enabled {
        return Err(CiGap {
            report,
            code: "INVARIANT_EXECUTION_DISABLED".into(),
            detail: "execution is disabled on this server; no-execution boundary preserved".into(),
        });
    }

    let check = CheckRequest {
        profile: profile_name.to_owned(),
        params: BTreeMap::new(),
    };
    run_one_with_spec(snapshot, execution, &check, Some(spec))
}

fn run_one(
    snapshot: &LocalSnapshot,
    execution: &Execution,
    check: &CheckRequest,
) -> Result<Option<CiFacts>, CiGap> {
    run_one_with_spec(snapshot, execution, check, None)
}

fn run_one_with_spec(
    snapshot: &LocalSnapshot,
    execution: &Execution,
    check: &CheckRequest,
    spec: Option<&FocusedTestSpec>,
) -> Result<Option<CiFacts>, CiGap> {
    let name = check.profile.as_str();
    let label = match spec {
        Some(s) => format!("{}:invariant:{}", check.label(), s.name),
        None => check.label(),
    };
    let gap = |code: &str, detail: String| CiGap {
        report: format!("execution:{label}"),
        code: code.into(),
        detail,
    };
    let argv = execution
        .command(name, &check.params)
        .map_err(|e| gap("EXECUTION_REFUSED", e.to_string()))?;
    let Some(profile) = execution.profiles.get(name) else {
        return Err(gap("EXECUTION_REFUSED", "profile is not defined".into()));
    };
    let ran = run_side(snapshot, profile, &argv, &label, SourceSide::Head, spec)
        .map_err(|e| gap("EXECUTION_FAILED", e))?;
    let Some(format) = profile.report else {
        return Ok(None);
    };
    let manifest = CiManifest {
        schema_version: SchemaVersion,
        job: format!("execution:{label}"),
        tested_oid: snapshot.snapshot.head.hex().to_owned(),
        toolchain: profile.image.clone(),
        target: "docker".into(),
        features: Vec::new(),
        command: Some(argv.join(" ")),
        config_sha256: None,
        environment: Some("isolated-docker".into()),
        job_url: None,
        target_tip_oid: None,
    };
    let import = |text: &str| {
        ci::import_as(
            snapshot,
            &format!("{label}.out"),
            text,
            Some(&manifest),
            Some(format),
            None,
        )
        .map_err(|e| gap("CI_REPORT_MALFORMED", e.to_string()))
    };
    let mut facts = import(&ran.stdout)?;
    facts.runner = Some(format!("{label} in {}", profile.image));
    facts.limitations.extend(ran.exit);
    if ran.left_out > 0 {
        facts.limitations.push(format!(
            "{} paths of the head were not in the check's workspace (secrets, links, \
             submodules, tool configs or size)",
            ran.left_out
        ));
    }

    if profile.compare_base {
        // The base run only labels head outcomes; it is never evidence of its own.
        let base =
            run_side(snapshot, profile, &argv, &label, SourceSide::DiffBase, spec).and_then(|r| {
                let facts = import(&r.stdout).map_err(|g| g.detail)?;
                Ok((r, facts))
            });
        match base {
            Ok((ran, base)) => {
                // A difference may come from an incomplete base workspace, so that is named too.
                facts
                    .limitations
                    .extend(ran.exit.map(|e| format!("BASE: {e}")));
                if ran.left_out > 0 {
                    facts.limitations.push(format!(
                        "BASE: {} paths of the diff base were not in the check's workspace",
                        ran.left_out
                    ));
                }

                facts.limitations.extend(differs(&base.tests, &facts.tests));
            }
            Err(e) => facts
                .limitations
                .push(format!("BASE_NOT_RUN: {e}; head outcomes are not compared")),
        }
    }

    Ok(Some(facts))
}

/// Head outcomes whose status on the diff base was different, by suite and name.
fn differs(base: &[CiTest], head: &[CiTest]) -> Vec<String> {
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

fn run_side(
    snapshot: &LocalSnapshot,
    profile: &ExecutionProfile,
    argv: &[String],
    name: &str,
    side: SourceSide,
    spec: Option<&FocusedTestSpec>,
) -> Result<Ran, String> {
    let io = |e: io::Error| e.to_string();
    let dir = tempfile::tempdir().map_err(io)?;
    let root = dir.path().canonicalize().map_err(io)?;
    let workspace = root.join("src");
    fs::create_dir(&workspace).map_err(io)?;
    let written = snapshot
        .materialize(side, &workspace, MAX_BLOB_BYTES)
        .map_err(|e| e.to_string())?;
    let stdout = root.join("stdout");
    let (program, rest) = argv.split_first().expect("argv starts with the executable");
    let mut mounts = vec![Mount {
        path: workspace.clone(),
        writable: true,
    }];
    let mut env = Vec::new();
    if let Some(spec) = spec {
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

    let job = Job {
        program: Path::new(program),
        args: rest.to_vec(),
        cwd: &workspace,
        mounts,
        env,
        timeout: Duration::from_secs(profile.timeout_seconds.into()),
    };
    let isolation = Isolation {
        memory_mb: profile.memory_mb,
        cpu_millis: profile.cpu_millis,
        pids: profile.pids,
    };
    // Docker exits 125 when `docker run` itself fails (missing image, bad runtime flags),
    // 126 when the command cannot be invoked, and 127 when it is not found in the image.
    // Newer Docker CLIs (29+) exit 1 when the daemon socket is unreachable; probe the daemon only
    // on that cold empty-stdout failure path so real test failures stay distinguishable.
    let exit = match sandbox::run_isolated(&profile.image, &job, &isolation, &stdout) {
        Ok(()) => None,
        Err(SandboxError::Exited { status, output, .. })
            if matches!(status.code(), Some(125..=127)) =>
        {
            return Err(format!("docker failed to run {name} ({status}): {output}"));
        }
        Err(SandboxError::Exited { status, output, .. })
            if fs::metadata(&stdout).is_ok_and(|m| m.len() == 0)
                && !sandbox::docker_daemon_reachable() =>
        {
            return Err(format!(
                "docker daemon unavailable for {name} ({status}): {output}"
            ));
        }
        Err(SandboxError::Exited { status, .. }) => Some(format!("{name} exited with {status}")),
        Err(e) => return Err(e.to_string()),
    };
    Ok(Ran {
        stdout: if profile.report.is_some() {
            fs::read_to_string(&stdout).map_err(io)?
        } else {
            String::new()
        },
        exit,
        left_out: written.skipped.len() + written.tool_configs.len() + written.over_budget,
    })
}
