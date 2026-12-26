//! Targeted checks. Every allowed profile runs on the pinned head, materialized into a fresh
//! workspace, in docker with no network, bounded memory, CPU and processes, and no secrets in its
//! environment or mounts. Its stdout is imported as a CI report bound to the head; a refusal or a
//! failure to run is a gap, never a passed check. With `compare_base` it also runs on the diff
//! base, bound strictly to `diff_base` so base evidence can never satisfy a head-bound check.

mod run;
mod runner;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use sych_core::config::{CheckRequest, Execution};
use sych_core::invariants::FocusedTestSpec;
use sych_core::{CiFacts, CiGap, Redactor, SourceSide};

use crate::git::LocalSnapshot;

#[cfg(test)]
use run::differs;
use run::run_one_with_spec;
pub use runner::{DockerRunner, IsolatedRunner, ProfileRunOutcome, SideRunOutput, SideRunRequest};

/// Facts of the profiles that ran and gaps of those that did not. Without requested `checks`
/// every allowed profile runs with no parameters; with them, only the requested ones run.
pub fn run_profiles(
    snapshot: &LocalSnapshot,
    execution: &Execution,
    checks: &[CheckRequest],
) -> (Vec<CiFacts>, Vec<CiGap>) {
    let out = run_profiles_detailed(snapshot, execution, checks, Redactor::builtin());
    (out.facts, out.gaps)
}

/// Runs all selected profiles via [`DockerRunner`], returning facts, structured comparisons, and
/// gaps.
pub fn run_profiles_detailed(
    snapshot: &LocalSnapshot,
    execution: &Execution,
    checks: &[CheckRequest],
    redactor: &Redactor,
) -> ProfileRunOutcome {
    run_profiles_with_runner(snapshot, execution, checks, redactor, &DockerRunner)
}

/// Runs all selected profiles through `runner` after enforcing the exact authorization boundary.
pub fn run_profiles_with_runner(
    snapshot: &LocalSnapshot,
    execution: &Execution,
    checks: &[CheckRequest],
    redactor: &Redactor,
    runner: &dyn IsolatedRunner,
) -> ProfileRunOutcome {
    let mut out = ProfileRunOutcome::default();
    for check in &selected(execution, checks) {
        let single = run_one_with_spec(snapshot, execution, check, None, redactor, runner);
        out.facts.extend(single.facts);
        out.comparisons.extend(single.comparisons);
        out.gaps.extend(single.gaps);
    }
    out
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
/// disabled server stays, so `run_one_with_spec` refuses it and the request leaves a gap.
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
    run_focused_invariant_check_with_runner(
        snapshot,
        execution,
        fork,
        profile_name,
        spec,
        Redactor::builtin(),
        &DockerRunner,
    )
    .map(|mut out| {
        out.facts
            .drain(..)
            .find(|f| f.side != Some(SourceSide::DiffBase))
    })
}

/// Like [`run_focused_invariant_check`], returning structured comparisons and base/head facts.
pub fn run_focused_invariant_check_with_runner(
    snapshot: &LocalSnapshot,
    execution: &Execution,
    fork: bool,
    profile_name: &str,
    spec: &FocusedTestSpec,
    redactor: &Redactor,
    runner: &dyn IsolatedRunner,
) -> Result<ProfileRunOutcome, CiGap> {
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
    let mut out = run_one_with_spec(snapshot, execution, &check, Some(spec), redactor, runner);
    if out.facts.is_empty() && !out.gaps.is_empty() {
        return Err(out.gaps.remove(0));
    }

    Ok(out)
}
