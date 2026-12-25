use std::collections::BTreeMap;
use std::process::Command;

use sych_core::config::ProfileArg;
use sych_core::invariants::{FocusedTestSpec, InvariantDomain};
use sych_core::{CiFormat, TestStatus};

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
    };
    Execution {
        enabled: true,
        allowed_profiles: vec!["outcomes".into()],
        profiles: BTreeMap::from([("outcomes".into(), profile)]),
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
