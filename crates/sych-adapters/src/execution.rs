//! Targeted checks. Every allowed profile runs on the pinned head, materialized into a fresh
//! workspace, in docker with no network, bounded memory, CPU and processes, and no secrets in its
//! environment or mounts. Its stdout is imported as a CI report bound to the head; a refusal or a
//! failure to run is a gap, never a passed check. With `compare_base` it also runs on the diff
//! base, bound strictly to `diff_base` so base evidence can never satisfy a head-bound check.

pub mod dispatch;
pub mod env_cache;
pub mod env_prepare;
mod repeated;
mod run;
mod runner;
#[cfg(test)]
mod tests;
pub mod typed_checks;

use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;

use sych_core::config::{CheckRequest, Execution};
use sych_core::invariants::FocusedTestSpec;
use sych_core::{CiFacts, CiGap, Redactor, SourceSide};

use crate::git::LocalSnapshot;

pub use dispatch::{
    ASSIGNMENT_TIMED_OUT_PREFIX, AssignmentDispatcher, CAPACITY_UNAVAILABLE_PREFIX, DispatchError,
    DispatchRequest, DispatchedRunner, ENVIRONMENT_INCOMPATIBLE_PREFIX, EVIDENCE_REJECTED_PREFIX,
    classify_dispatch_gap,
};
pub use env_cache::{PreparedTemplate, TemplateCache, TrialWorkspace};
pub use env_prepare::{
    CleanFixturePreparer, ENV_SETUP_FAILED_PREFIX, EnvironmentPreparer, load_approved_recipe,
    resolve_environment_spec,
};
pub use repeated::{
    RepeatedScenarioInput, RepeatedScenarioOutcome, run_derived_scenario_rounds,
    run_repeated_scenario,
};
use run::run_one_with_spec;
#[cfg(test)]
use runner::differs;
pub use runner::{
    CANCELLED_PREFIX, CapturedArtifact, DockerRunner, IsolatedRunner, ProfileRunOutcome,
    RESET_FAILED_PREFIX, SideRunOutput, SideRunRequest, materialize_fresh_workspace,
};
pub use typed_checks::{
    BrowserCheckExecution, BrowserRuntimeConfig, FunctionalActionHandler, FunctionalActionOutput,
    TypedCheckRuntime, browser_artifact_role, execute_browser_check, execute_typed_plan,
    validate_profile_and_plan, validate_read_only_sql,
};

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

/// Runs all selected profiles via [`DockerRunner`], returning facts, structured comparisons,
/// multi-round stability decisions, and gaps.
pub fn run_profiles_detailed(
    snapshot: &LocalSnapshot,
    execution: &Execution,
    checks: &[CheckRequest],
    redactor: &Redactor,
) -> ProfileRunOutcome {
    run_profiles_with_cancel(snapshot, execution, checks, redactor, &DockerRunner, None)
}

/// Runs all selected profiles through `runner` after enforcing the exact authorization boundary.
pub fn run_profiles_with_runner(
    snapshot: &LocalSnapshot,
    execution: &Execution,
    checks: &[CheckRequest],
    redactor: &Redactor,
    runner: &dyn IsolatedRunner,
) -> ProfileRunOutcome {
    run_profiles_with_cancel(snapshot, execution, checks, redactor, runner, None)
}

/// Like [`run_profiles_with_runner`], stopping cooperatively when `cancel` flips.
pub fn run_profiles_with_cancel(
    snapshot: &LocalSnapshot,
    execution: &Execution,
    checks: &[CheckRequest],
    redactor: &Redactor,
    runner: &dyn IsolatedRunner,
    cancel: Option<&AtomicBool>,
) -> ProfileRunOutcome {
    let mut out = ProfileRunOutcome::default();
    for check in &selected(execution, checks) {
        let single = run_one_with_spec(snapshot, execution, check, None, redactor, runner, cancel);
        out.facts.extend(single.facts);
        out.comparisons.extend(single.comparisons);
        out.decisions.extend(single.decisions);
        out.sequences.extend(single.sequences);
        out.browser_artifacts.extend(single.browser_artifacts);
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
        .filter(|p| {
            // Profiles configured strictly as head-blind `#370` operation contracts (no static
            // checks or profile expectations) are driven only by validated derived scenarios.
            !execution.profiles.get(p.as_str()).is_some_and(|prof| {
                prof.expectations.is_empty()
                    && prof
                        .typed_checks
                        .as_ref()
                        .is_some_and(|t| t.derive_expectations && t.checks.is_empty())
            })
        })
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

/// Inputs for [`run_focused_invariant_check_request`].
pub struct FocusedCheckRequest<'a> {
    pub snapshot: &'a LocalSnapshot,
    pub execution: &'a Execution,
    pub fork: bool,
    pub profile_name: &'a str,
    pub spec: &'a FocusedTestSpec,
    pub redactor: &'a Redactor,
    pub runner: &'a dyn IsolatedRunner,
    pub cancel: Option<&'a AtomicBool>,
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
    run_focused_invariant_check_request(&FocusedCheckRequest {
        snapshot,
        execution,
        fork,
        profile_name,
        spec,
        redactor,
        runner,
        cancel: None,
    })
}

/// Runs an opt-in isolated invariant check through `req.runner`, stopping cooperatively when
/// `req.cancel` flips.
pub fn run_focused_invariant_check_request(
    req: &FocusedCheckRequest<'_>,
) -> Result<ProfileRunOutcome, CiGap> {
    let report = format!("execution:{}:invariant:{}", req.profile_name, req.spec.name);
    if req.fork {
        return Err(CiGap {
            report,
            code: "EXECUTION_REFUSED".into(),
            detail: "the head is from a fork; its code does not run".into(),
        });
    }

    if !req.execution.enabled {
        return Err(CiGap {
            report,
            code: "INVARIANT_EXECUTION_DISABLED".into(),
            detail: "execution is disabled on this server; no-execution boundary preserved".into(),
        });
    }

    let check = CheckRequest {
        profile: req.profile_name.to_owned(),
        params: BTreeMap::new(),
    };
    let mut out = run_one_with_spec(
        req.snapshot,
        req.execution,
        &check,
        Some(req.spec),
        req.redactor,
        req.runner,
        req.cancel,
    );
    if out.facts.is_empty() && out.decisions.is_empty() && !out.gaps.is_empty() {
        return Err(out.gaps.remove(0));
    }

    Ok(out)
}
