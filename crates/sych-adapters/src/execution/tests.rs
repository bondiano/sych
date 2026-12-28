use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use sych_core::config::{ExecutionProfile, ProfileArg};
use sych_core::invariants::{FocusedTestSpec, InvariantDomain};
use sych_core::runtime_obs::{
    ComparisonGapCode, ObservationComparisonStatus, ScalarDiff, ScalarValue,
};
use sych_core::{CiFormat, CiTest, TestStatus};

use super::*;
use crate::git::SnapshotRequest;

fn snapshot(dir: &Path) -> LocalSnapshot {
    snapshot_of(dir, &[("a.txt", "a\n")], &[("a.txt", "b\n")])
}

fn snapshot_of(dir: &Path, base: &[(&str, &str)], head: &[(&str, &str)]) -> LocalSnapshot {
    let git = |args: &[&str]| {
        let ok = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .expect("git")
            .success();
        assert!(ok, "git {args:?}");
    };
    let write = |files: &[(&str, &str)]| {
        for (path, text) in files {
            fs::write(dir.join(path), text).expect("write");
        }
    };
    git(&["init", "-q", "-b", "main"]);
    write(base);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "base"]);
    git(&["branch", "target"]);
    write(head);
    git(&["add", "-A"]);
    git(&["commit", "-qm", "head"]);
    LocalSnapshot::capture(&SnapshotRequest {
        repo: dir,
        base: "target",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snapshot")
}

fn execution(args: Vec<ProfileArg>) -> Execution {
    let profile = ExecutionProfile {
        image:
            "alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc"
                .into(),
        executable: "/bin/sh".into(),
        args,
        timeout_seconds: 60,
        report: Some(CiFormat::SychManifest),
        memory_mb: 256,
        cpu_millis: 500,
        pids: 64,
        compare_base: false,
        structured_observations: false,
        seed: None,
        stability: None,
        expectations: Vec::new(),
        typed_checks: None,
        environment_recipe: None,
        platform: None,
    };
    Execution {
        enabled: true,
        allowed_profiles: vec!["outcomes".into()],
        profiles: BTreeMap::from([("outcomes".into(), profile)]),
        max_kept_checks_per_review: None,
        max_kept_check_seconds: None,
        remote_dispatch: None,
    }
}

fn sample_spec() -> FocusedTestSpec {
    FocusedTestSpec {
        name: "reject_reopen_cancelled".into(),
        domain: InvariantDomain::StateTransition,
        invariant_statement: "cancelled orders cannot transition to paid".into(),
        setup: "order in Cancelled state".into(),
        action: "call mark_paid".into(),
        expected_events: vec!["InvalidTransitionError".into()],
        target_tests: vec!["test_cancelled_is_terminal".into()],
    }
}

#[test]
fn a_fork_runs_nothing_and_each_check_it_would_run_is_a_gap() {
    let enabled = execution(Vec::new());
    let gaps = refused_for_fork(&enabled, &[]);
    let shown: Vec<_> = gaps
        .iter()
        .map(|g| (g.report.as_str(), g.code.as_str()))
        .collect();
    assert_eq!(shown, [("execution:outcomes", "EXECUTION_REFUSED")]);
    assert!(gaps[0].detail.contains("fork"));
    assert!(
        refused_for_fork(&Execution::default(), &[]).is_empty(),
        "{:?}",
        refused_for_fork(&Execution::default(), &[])
    );
}

#[test]
fn focused_invariant_check_refuses_forks_disabled_server_and_unlisted_profiles() {
    let dir = tempfile::tempdir().expect("tempdir");
    let snap = snapshot(dir.path());
    let spec = sample_spec();

    let enabled = execution(Vec::new());
    let fork_err = run_focused_invariant_check(&snap, &enabled, true, "outcomes", &spec)
        .expect_err("fork must be refused");
    assert_eq!(fork_err.code, "EXECUTION_REFUSED");
    assert!(fork_err.detail.contains("fork"));

    let disabled = Execution::default();
    let off_err = run_focused_invariant_check(&snap, &disabled, false, "outcomes", &spec)
        .expect_err("disabled server must preserve no-execution boundary");
    assert_eq!(off_err.code, "INVARIANT_EXECUTION_DISABLED");

    let unlisted_err = run_focused_invariant_check(&snap, &enabled, false, "unlisted", &spec)
        .expect_err("unlisted profile must be refused");
    assert_eq!(unlisted_err.code, "EXECUTION_REFUSED");
    assert!(unlisted_err.detail.contains("not allowed"));
}

#[test]
fn disabled_runs_nothing_and_a_refusal_is_a_gap() {
    let dir = tempfile::tempdir().expect("tempdir");
    let snap = snapshot(dir.path());
    let off = Execution::default();
    let (facts, gaps) = run_profiles(&snap, &off, &[]);
    assert!(facts.is_empty() && gaps.is_empty());
    let asked = CheckRequest {
        profile: "outcomes".into(),
        params: BTreeMap::new(),
    };
    let (facts, gaps) = run_profiles(&snap, &off, &[asked]);
    assert!(facts.is_empty(), "{facts:?}");
    assert_eq!(
        (gaps[0].code.as_str(), gaps[0].detail.as_str()),
        ("EXECUTION_REFUSED", "execution is disabled on this server"),
        "a requested check is never dropped silently"
    );

    let needs_param = execution(vec![ProfileArg::Choice {
        param: "flags".into(),
        one_of: vec!["-x".into()],
    }]);
    let (facts, gaps) = run_profiles(&snap, &needs_param, &[]);
    assert!(facts.is_empty(), "{facts:?}");
    assert_eq!(gaps[0].code, "EXECUTION_REFUSED");

    let check = |profile: &str, value: &str| CheckRequest {
        profile: profile.into(),
        params: BTreeMap::from([("flags".into(), value.into())]),
    };
    let (facts, gaps) = run_profiles(
        &snap,
        &needs_param,
        &[check("outcomes", "-x; id"), check("other", "-x")],
    );
    assert!(facts.is_empty(), "{facts:?}");
    let reports: Vec<&str> = gaps.iter().map(|g| g.report.as_str()).collect();
    assert_eq!(
        reports,
        [
            r#"execution:outcomes{"flags":"-x; id"}"#,
            r#"execution:other{"flags":"-x"}"#
        ],
        "a check is named with its parameters"
    );
    let details: Vec<&str> = gaps.iter().map(|g| g.detail.as_str()).collect();
    assert_eq!(
        details,
        [
            "parameter `flags` value `-x; id` is not one of the profile's choices",
            "profile `other` is not allowed",
        ]
    );
}

/// Needs a Docker daemon: `cargo test -p sych-adapters -- --ignored execution`.
#[test]
#[ignore = "needs docker"]
fn a_profile_runs_offline_on_the_head_and_its_stdout_is_bound_evidence() {
    let dir = tempfile::tempdir().expect("tempdir");
    let snap = snapshot(dir.path());
    let script = "grep -q b a.txt || exit 3; \
                  if wget -q -T 3 -O- http://1.1.1.1 >/dev/null 2>&1; then net=1; else net=0; fi; \
                  printf '{\"schema_version\":1,\"commands\":[{\"name\":\"head-read net=%s\",\"exit_code\":0}]}' $net";
    let (facts, gaps) = run_profiles(
        &snap,
        &execution(vec![
            ProfileArg::Literal("-c".into()),
            ProfileArg::Literal(script.into()),
        ]),
        &[],
    );
    assert!(gaps.is_empty(), "{gaps:?}");
    let f = &facts[0];
    assert_eq!(
        f.tests[0].name, "head-read net=0",
        "the head is mounted, the network is not"
    );
    assert!(f.bound_to(&snap.snapshot));
    assert!(
        f.runner
            .as_deref()
            .is_some_and(|r| r.starts_with("outcomes in alpine"))
    );
}

#[test]
fn an_outcome_that_differs_from_the_base_is_named() {
    let t = |name: &str, status| CiTest {
        name: name.into(),
        suite: "assertion".into(),
        file: None,
        status,
        message: None,
    };
    let base = [
        t("retry", TestStatus::Passed),
        t("order", TestStatus::Passed),
    ];
    let head = [
        t("retry", TestStatus::Failed),
        t("order", TestStatus::Passed),
        t("new", TestStatus::Failed),
    ];
    assert_eq!(
        differs(&base, &head),
        ["BASE_DIFFERS: assertion/retry is Passed on the diff base and Failed on the head"]
    );
}

/// The retry/outbox trace of eval case go-outbox-goroutine: the base retries a publish after a
/// crash, the head drops it. Needs docker: `cargo test -p sych-adapters -- --ignored
/// execution`.
#[test]
#[ignore = "needs docker"]
fn a_retry_trace_on_base_and_head_names_the_broken_event_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    let check = "events=; crashed=; \
         publish() { if [ -z \"$crashed\" ]; then crashed=1; events=\"$events crash\"; return 1; fi; events=\"$events publish\"; }\n\
         . ./relay.sh\n\
         relay\n\
         json=$(printf '%s\\n' $events | sed 's/.*/\"&\"/' | paste -sd, -)\n\
         printf '{\"schema_version\":1,\"assertions\":[{\"name\":\"publish retried after a crash\",\"expected\":[\"commit\",\"crash\",\"publish\"],\"observed\":[%s]}]}' \"$json\"\n";
    let snap = snapshot_of(
        dir.path(),
        &[
            (".env", "TOKEN=x\n"),
            ("check.sh", check),
            (
                "relay.sh",
                "relay() { events=\"commit\"; publish || publish; }\n",
            ),
        ],
        &[(
            "relay.sh",
            "relay() { events=\"commit\"; publish || true; }\n",
        )],
    );
    let mut e = execution(vec![ProfileArg::Choice {
        param: "script".into(),
        one_of: vec!["check.sh".into()],
    }]);
    let p = e.profiles.get_mut("outcomes").expect("profile");
    p.compare_base = true;
    let check = CheckRequest {
        profile: "outcomes".into(),
        params: BTreeMap::from([("script".into(), "check.sh".into())]),
    };
    let (facts, gaps) = run_profiles(&snap, &e, &[check]);
    assert!(gaps.is_empty(), "{gaps:?}");
    let f = &facts[0];
    assert_eq!(
        f.tests[0].status,
        TestStatus::Failed,
        "{:?}",
        f.tests[0].message
    );
    assert!(
        f.limitations.iter().any(|l| l
            == "BASE_DIFFERS: assertion/publish retried after a crash is Passed on the diff base and Failed on the head"),
        "{:?}",
        f.limitations
    );
    assert!(
        f.limitations
            .iter()
            .any(|l| l == "BASE: 1 paths of the diff base were not in the check's workspace"),
        "{:?}",
        f.limitations
    );
    assert!(f.bound_to(&snap.snapshot));
}

#[derive(Default)]
struct CountingRunner {
    calls: AtomicUsize,
    head_stdout: Option<Result<String, String>>,
    base_stdout: Option<Result<String, String>>,
}

impl IsolatedRunner for CountingRunner {
    fn run_side(&self, req: &SideRunRequest<'_>) -> Result<SideRunOutput, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let side_env = req
            .env
            .iter()
            .find(|(k, _)| k == "SYCH_OBSERVATION_SIDE")
            .map(|(_, v)| v.as_str());
        let commit_env = req
            .env
            .iter()
            .find(|(k, _)| k == "SYCH_OBSERVATION_COMMIT")
            .map(|(_, v)| v.as_str());
        match req.side {
            SourceSide::Head => {
                assert_eq!(side_env, Some("head"));
                assert_eq!(commit_env, Some(req.snapshot.snapshot.head.hex()));
                let stdout = self
                    .head_stdout
                    .clone()
                    .unwrap_or_else(|| Ok(String::new()))?;
                Ok(SideRunOutput {
                    stdout,
                    exit: None,
                    left_out: 0,
                    artifacts: Vec::new(),
                })
            }
            SourceSide::DiffBase => {
                assert_eq!(side_env, Some("diff_base"));
                assert_eq!(commit_env, Some(req.snapshot.snapshot.diff_base.hex()));
                let stdout = self
                    .base_stdout
                    .clone()
                    .unwrap_or_else(|| Ok(String::new()))?;
                Ok(SideRunOutput {
                    stdout,
                    exit: None,
                    left_out: 0,
                    artifacts: Vec::new(),
                })
            }
            SourceSide::TargetTip => unreachable!("unexpected side"),
        }
    }
}

fn structured_execution(format: CiFormat, structured: bool, compare_base: bool) -> Execution {
    let mut e = execution(vec![ProfileArg::Literal("run".into())]);
    let p = e.profiles.get_mut("outcomes").expect("profile");
    p.report = Some(format);
    p.compare_base = compare_base;
    p.structured_observations = structured;
    p.seed = Some("seed-1".into());
    e
}

#[test]
fn structured_observations_keep_base_and_head_distinct_and_redact_secrets() {
    let dir = tempfile::tempdir().expect("tempdir");
    let snap = snapshot(dir.path());
    let exec = structured_execution(CiFormat::RuntimeObservation, true, true);
    let base_json = r#"{"schema_version":1,"scenario_id":"checkout","observations":[{"id":"o1","exit_code":0,"scalars":{"order_total":900,"api_key":"secret-token-12345"},"events":["price","create"]}]}"#;
    let head_json = r#"{"schema_version":1,"scenario_id":"checkout","observations":[{"id":"o1","exit_code":0,"scalars":{"order_total":1000,"api_key":"secret-token-67890"},"events":["price","create"]}]}"#;

    let runner = CountingRunner {
        head_stdout: Some(Ok(head_json.into())),
        base_stdout: Some(Ok(base_json.into())),
        ..CountingRunner::default()
    };
    let out = run_profiles_with_runner(&snap, &exec, &[], Redactor::builtin(), &runner);
    assert_eq!(out.gaps, Vec::new());
    assert_eq!(out.facts.len(), 2, "head and base facts stay separate");
    let head_f = out
        .facts
        .iter()
        .find(|f| f.side == Some(SourceSide::Head))
        .expect("head fact");
    let base_f = out
        .facts
        .iter()
        .find(|f| f.side == Some(SourceSide::DiffBase))
        .expect("base fact");
    assert!(head_f.bound_to(&snap.snapshot));
    assert!(head_f.head_bound());
    assert!(
        !base_f.bound_to(&snap.snapshot) && !base_f.head_bound(),
        "base evidence can never satisfy a head-bound check"
    );
    assert_eq!(
        base_f.manifest.as_ref().map(|m| m.tested_oid.as_str()),
        Some(snap.snapshot.diff_base.hex())
    );
    assert_eq!(
        head_f.manifest.as_ref().map(|m| m.tested_oid.as_str()),
        Some(snap.snapshot.head.hex())
    );

    let cmp = &out.comparisons[0];
    assert_eq!(cmp.status, ObservationComparisonStatus::Changed);
    assert_eq!(cmp.base_evidence_id, Some(base_f.evidence_id()));
    assert_eq!(cmp.head_evidence_id, Some(head_f.evidence_id()));
    assert_ne!(cmp.base_evidence_id, cmp.head_evidence_id);
    assert_eq!(
        cmp.diffs[0].scalar_diffs,
        vec![ScalarDiff::Changed {
            field: "order_total".into(),
            base: ScalarValue::Integer(900),
            head: ScalarValue::Integer(1000),
        }],
        "secret api_key values must both redact to [REDACTED] and never leak"
    );
    let dumped = serde_json::to_string(&out.comparisons).expect("json");
    assert!(!dumped.contains("secret-token-"), "{dumped}");
}

#[test]
fn structured_base_failures_keep_head_usable_and_legacy_and_refusals_hold() {
    let dir = tempfile::tempdir().expect("tempdir");
    let snap = snapshot(dir.path());
    let exec = structured_execution(CiFormat::RuntimeObservation, true, true);
    let head_json = r#"{"schema_version":1,"scenario_id":"checkout","observations":[{"id":"o1","exit_code":0,"scalars":{"order_total":1000},"events":["price","create"]}]}"#;

    let base_fail = CountingRunner {
        head_stdout: Some(Ok(head_json.into())),
        base_stdout: Some(Err("docker failed to start base".into())),
        ..CountingRunner::default()
    };
    let out_fail = run_profiles_with_runner(&snap, &exec, &[], Redactor::builtin(), &base_fail);
    assert_eq!(out_fail.facts.len(), 1);
    assert!(out_fail.facts[0].bound_to(&snap.snapshot));
    assert_eq!(
        out_fail.comparisons[0].status,
        ObservationComparisonStatus::Incomplete
    );
    assert_eq!(
        out_fail.comparisons[0].gaps[0].code,
        ComparisonGapCode::BaseExecutionFailed
    );
    assert_eq!(
        out_fail.comparisons[0].head_evidence_id,
        Some(out_fail.facts[0].evidence_id())
    );
    assert!(out_fail.comparisons[0].base_evidence_id.is_none());

    let base_bad = CountingRunner {
        head_stdout: Some(Ok(head_json.into())),
        base_stdout: Some(Ok("{not valid json".into())),
        ..CountingRunner::default()
    };
    let out_bad = run_profiles_with_runner(&snap, &exec, &[], Redactor::builtin(), &base_bad);
    assert_eq!(out_bad.facts.len(), 1);
    assert!(out_bad.facts[0].bound_to(&snap.snapshot));
    assert_eq!(
        out_bad.comparisons[0].gaps[0].code,
        ComparisonGapCode::BaseParseFailed
    );

    let disabled_runner = CountingRunner::default();
    let off = Execution::default();
    let _ = run_profiles_with_runner(
        &snap,
        &off,
        &[CheckRequest {
            profile: "outcomes".into(),
            params: BTreeMap::new(),
        }],
        Redactor::builtin(),
        &disabled_runner,
    );
    let _ = run_profiles_with_runner(
        &snap,
        &exec,
        &[CheckRequest {
            profile: "unapproved".into(),
            params: BTreeMap::new(),
        }],
        Redactor::builtin(),
        &disabled_runner,
    );
    assert_eq!(
        disabled_runner.calls.load(Ordering::SeqCst),
        0,
        "disabled execution and unapproved profiles must launch zero processes"
    );

    let legacy_exec = structured_execution(CiFormat::SychManifest, false, true);
    let legacy_runner = CountingRunner {
        head_stdout: Some(Ok(
            r#"{"schema_version":1,"commands":[{"name":"ok","exit_code":0}]}"#.into(),
        )),
        base_stdout: Some(Ok(
            r#"{"schema_version":1,"commands":[{"name":"ok","exit_code":0}]}"#.into(),
        )),
        ..CountingRunner::default()
    };
    let legacy_out = run_profiles_with_runner(
        &snap,
        &legacy_exec,
        &[],
        Redactor::builtin(),
        &legacy_runner,
    );
    assert_eq!(legacy_out.comparisons, Vec::new());
    assert_eq!(legacy_out.facts.len(), 1);
    assert!(legacy_out.facts[0].side.is_none());
    assert!(legacy_out.facts[0].runtime_observations.is_none());
}
