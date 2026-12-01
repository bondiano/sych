//! Real-entry-path tests for `scripts/with-slot`, heavy `justfile` slot recipes, `just setup`,
//! and `hk.pkl` staged-file (`pre-commit` / `hk check`) and `pre-push` hook configuration.

#![cfg(unix)]

mod common;
#[path = "hooks_and_slots/hk_hooks.rs"]
mod hk_hooks;
#[path = "hooks_and_slots/support.rs"]
mod support;

use std::os::unix::fs::symlink;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;
use std::{env, fs};

use support::{
    ChildGuard, SlotSandbox, available_backends, base_slot_command, create_two_worktrees,
    install_exec, install_repo_copy, repo_root, tool_on_path, wait_until,
};

#[test]
fn nested_just_check_holds_single_slot_without_deadlocking_at_max_slots_one() {
    let just = tool_on_path("just").expect("just installed in dev/CI toolchain");
    for backend in available_backends() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        install_repo_copy(&repo);
        let sandbox = SlotSandbox::new(tmp.path());
        let lint_gate = tmp.path().join("release-lint");
        let lint_entered = tmp.path().join("release-lint.entered");

        let mut check_guard = ChildGuard::new(
            sandbox
                .command(&just)
                .current_dir(&repo)
                .arg("check")
                .env("SYCH_MAX_SLOTS", "1")
                .env("SYCH_SLOT_BACKEND", backend)
                .env("FAKE_LABEL", "check-owner")
                .env("FAKE_TEST_HOLD_SECONDS", "0.05")
                .env("HOLD_IN_LINT_GATE", &lint_gate)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn just check"),
        );

        wait_until(
            Duration::from_secs(30),
            || lint_entered.exists(),
            "just check entering lint under held slot",
        );

        let mut contender_guard = ChildGuard::new(
            sandbox
                .command(&just)
                .current_dir(&repo)
                .arg("test")
                .env("SYCH_MAX_SLOTS", "1")
                .env("SYCH_SLOT_BACKEND", backend)
                .env("FAKE_LABEL", "contender")
                .env("FAKE_TEST_HOLD_SECONDS", "0.02")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn contender just test"),
        );

        thread::sleep(Duration::from_millis(80));
        let mid_log = fs::read_to_string(&sandbox.log_file).expect("read mid log");
        assert!(
            !mid_log.contains("contender"),
            "contender must wait while just check holds the single slot ({backend}):\n{mid_log}"
        );

        fs::write(&lint_gate, "go").expect("release lint gate");
        assert_eq!(check_guard.wait_with_output().status.code(), Some(0));
        assert_eq!(contender_guard.wait_with_output().status.code(), Some(0));

        let final_log = fs::read_to_string(&sandbox.log_file).expect("read final log");
        let lines: Vec<&str> = final_log.lines().collect();
        let web_idx = lines
            .iter()
            .position(|l| l.starts_with("PNPM check-owner check held=1 slot=0"))
            .unwrap_or_else(|| panic!("missing web-check under slot 0 ({backend}):\n{final_log}"));
        let contender_idx = lines
            .iter()
            .position(|l| l.contains("contender"))
            .unwrap_or_else(|| panic!("missing contender entry ({backend}):\n{final_log}"));
        assert!(web_idx < contender_idx);
        assert!(
            lines
                .iter()
                .filter(|l| (l.starts_with("CARGO ") || l.starts_with("PNPM "))
                    && l.contains("check-owner"))
                .all(|l| l.contains("held=1 slot=0")),
            "every nested recipe must reuse slot 0 with SYCH_SLOT_HELD=1 ({backend}):\n{final_log}"
        );
    }
}

#[test]
fn parallel_just_test_across_two_git_worktrees_serializes_at_max_slots_one() {
    let just = tool_on_path("just").expect("just installed in dev/CI toolchain");
    for backend in available_backends() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (wt1, wt2) = create_two_worktrees(tmp.path());
        let sandbox = SlotSandbox::new(tmp.path());

        let mut g1 = ChildGuard::new(
            sandbox
                .command(&just)
                .current_dir(&wt1)
                .arg("test")
                .env("SYCH_MAX_SLOTS", "1")
                .env("SYCH_SLOT_BACKEND", backend)
                .env("FAKE_LABEL", "wt1")
                .env("FAKE_TEST_HOLD_SECONDS", "0.15")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn wt1 just test"),
        );
        let mut g2 = ChildGuard::new(
            sandbox
                .command(&just)
                .current_dir(&wt2)
                .arg("test")
                .env("SYCH_MAX_SLOTS", "1")
                .env("SYCH_SLOT_BACKEND", backend)
                .env("FAKE_LABEL", "wt2")
                .env("FAKE_TEST_HOLD_SECONDS", "0.15")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn wt2 just test"),
        );

        assert_eq!(g1.wait_with_output().status.code(), Some(0));
        assert_eq!(g2.wait_with_output().status.code(), Some(0));

        let log = fs::read_to_string(&sandbox.log_file).expect("read log");
        assert!(
            !log.contains("OVERLAP"),
            "concurrent worktrees overlapped with SYCH_MAX_SLOTS=1 ({backend}):\n{log}"
        );
        let enter_exit: Vec<&str> = log
            .lines()
            .filter(|l| l.starts_with("ENTER ") || l.starts_with("EXIT "))
            .collect();
        assert_eq!(enter_exit.len(), 4, "unexpected events ({backend}):\n{log}");
        let first_wt = enter_exit[0].strip_prefix("ENTER ").expect("ENTER prefix");
        let second_wt = if first_wt == "wt1" { "wt2" } else { "wt1" };
        assert_eq!(
            enter_exit,
            vec![
                format!("ENTER {first_wt}"),
                format!("EXIT {first_wt}"),
                format!("ENTER {second_wt}"),
                format!("EXIT {second_wt}"),
            ]
        );
    }
}

#[test]
fn ci_true_and_sych_no_lock_bypass_held_slot_even_without_flock() {
    let just = tool_on_path("just").expect("just installed in dev/CI toolchain");
    for backend in available_backends() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (wt1, wt2) = create_two_worktrees(tmp.path());
        let sandbox = SlotSandbox::new(tmp.path());

        let barrier = tmp.path().join("hold-slot");
        let holder_entered = tmp.path().join("holder.entered");
        let hold_script = install_exec(
            tmp.path(),
            "hold.sh",
            &format!(
                "#!/usr/bin/env bash\ntouch \"{}\"\nwhile [[ ! -f \"{}\" ]]; do sleep 0.02; done\n",
                holder_entered.display(),
                barrier.display(),
            ),
        );
        let mut holder_guard = ChildGuard::new(
            sandbox
                .command(&wt1.join("scripts/with-slot"))
                .arg(&hold_script)
                .env("SYCH_MAX_SLOTS", "1")
                .env("SYCH_SLOT_BACKEND", backend)
                .spawn()
                .expect("spawn slot holder"),
        );

        wait_until(
            Duration::from_secs(30),
            || holder_entered.exists(),
            "holder acquires single slot",
        );

        for (env_key, env_val, label) in [
            ("CI", "true", "ci-bypass"),
            ("SYCH_NO_LOCK", "1", "nolock-bypass"),
        ] {
            let out = sandbox
                .command(&just)
                .current_dir(&wt2)
                .arg("test")
                .env("SYCH_MAX_SLOTS", "1")
                .env("SYCH_SLOT_BACKEND", "unvalidated-when-bypassed")
                .env(env_key, env_val)
                .env("FAKE_LABEL", label)
                .env("FAKE_TEST_HOLD_SECONDS", "0.01")
                .env("EXPECTED_MAX_CONCURRENT", "2")
                .output()
                .expect("run bypassed just test");
            assert_eq!(out.status.code(), Some(0));
        }

        fs::write(&barrier, "done").expect("release holder");
        assert_eq!(holder_guard.wait_with_output().status.code(), Some(0));
    }
}

#[test]
fn default_max_slots_allows_two_concurrent_holders_and_queues_third() {
    let slot_script = repo_root().join("scripts/with-slot");
    let tmp = tempfile::tempdir().expect("tempdir");
    let slot_dir = tmp.path().join("slots");
    let path_env = env::var("PATH").unwrap_or_default();
    let release = tmp.path().join("release");

    let worker = install_exec(
        tmp.path(),
        "worker.sh",
        &format!(
            "#!/usr/bin/env bash\nset -euo pipefail\nprintf '%s\\n' \"${{SYCH_SLOT_INDEX}}\" > \"{dir}/entered.$1\"\nwhile [[ ! -f \"{rel}\" ]]; do sleep 0.02; done\n",
            dir = tmp.path().display(),
            rel = release.display(),
        ),
    );

    let mut g1 = ChildGuard::new(
        base_slot_command(&slot_script, &slot_dir, &path_env)
            .arg(&worker)
            .arg("one")
            .spawn()
            .expect("worker one"),
    );
    let mut g2 = ChildGuard::new(
        base_slot_command(&slot_script, &slot_dir, &path_env)
            .arg(&worker)
            .arg("two")
            .spawn()
            .expect("worker two"),
    );

    wait_until(
        Duration::from_secs(30),
        || tmp.path().join("entered.one").exists() && tmp.path().join("entered.two").exists(),
        "two workers enter concurrently under default SYCH_MAX_SLOTS=2",
    );

    let mut g3 = ChildGuard::new(
        base_slot_command(&slot_script, &slot_dir, &path_env)
            .arg(&worker)
            .arg("three")
            .spawn()
            .expect("worker three"),
    );

    thread::sleep(Duration::from_millis(80));
    assert!(
        !tmp.path().join("entered.three").exists(),
        "third worker must queue while both default slots are held"
    );

    fs::write(&release, "go").expect("release workers");
    assert_eq!(g1.wait_with_output().status.code(), Some(0));
    assert_eq!(g2.wait_with_output().status.code(), Some(0));
    assert_eq!(g3.wait_with_output().status.code(), Some(0));
    assert!(tmp.path().join("entered.three").exists());
}

#[test]
fn mkdir_backend_reclaims_dead_owner_and_rejects_invalid_or_symlink_inputs() {
    let slot_script = repo_root().join("scripts/with-slot");
    let tmp = tempfile::tempdir().expect("tempdir");
    let path_env = env::var("PATH").unwrap_or_default();

    let bad_max = Command::new(&slot_script)
        .env("CI", "true")
        .env("SYCH_MAX_SLOTS", "0")
        .arg("true")
        .output()
        .expect("run invalid SYCH_MAX_SLOTS");
    assert_eq!(bad_max.status.code(), Some(2));

    let real_target = tmp.path().join("real-target");
    fs::create_dir_all(&real_target).expect("real target");
    let link_slot_dir = tmp.path().join("symlink-slots");
    symlink(&real_target, &link_slot_dir).expect("create symlink");
    let symlink_out = base_slot_command(&slot_script, &link_slot_dir, &path_env)
        .env("SYCH_SLOT_BACKEND", "mkdir")
        .arg("true")
        .output()
        .expect("run symlinked slot dir");
    assert_eq!(symlink_out.status.code(), Some(2));

    let slot_dir = tmp.path().join("slots");
    let stale_lock = slot_dir.join("slot-0.lock.d");
    fs::create_dir_all(&stale_lock).expect("create stale lock");
    let mut short_lived = Command::new("true").spawn().expect("spawn short-lived");
    let dead_pid = short_lived.id();
    let _ = short_lived.wait();
    fs::write(stale_lock.join("owner"), format!("{dead_pid} dead_token\n"))
        .expect("write dead owner");

    let reclaim_out = base_slot_command(&slot_script, &slot_dir, &path_env)
        .env("SYCH_MAX_SLOTS", "1")
        .env("SYCH_SLOT_BACKEND", "mkdir")
        .arg("true")
        .output()
        .expect("reclaim stale lock");
    assert_eq!(reclaim_out.status.code(), Some(0));
    assert!(!stale_lock.exists());
}

#[test]
fn sigint_and_sigterm_forward_to_process_group_and_await_descendant_quiescence() {
    let slot_script = repo_root().join("scripts/with-slot");
    let path_env = env::var("PATH").unwrap_or_default();

    for backend in available_backends() {
        for (sig, expected_code) in [("INT", 130), ("TERM", 143)] {
            let tmp = tempfile::tempdir().expect("tempdir");
            let slot_dir = tmp.path().join("slots");
            let timeline = tmp.path().join("timeline.log");
            let ready = tmp.path().join("grandchild.ready");

            let parent_with_grandchild = install_exec(
                tmp.path(),
                "parent-with-grandchild.sh",
                &format!(
                    "#!/usr/bin/env bash\n(\n  trap 'sleep 0.14; echo GRANDCHILD_QUIESCED >> \"{log}\"; exit 0' {sig}\n  touch \"{rdy}\"\n  while true; do sleep 0.02; done\n) &\ntrap 'exit 0' {sig}\nwhile true; do sleep 0.02; done\n",
                    log = timeline.display(),
                    rdy = ready.display(),
                    sig = sig,
                ),
            );
            let waiter_cmd = install_exec(
                tmp.path(),
                "waiter.sh",
                &format!(
                    "#!/usr/bin/env bash\necho WAITER_ACQUIRED >> \"{}\"\n",
                    timeline.display(),
                ),
            );

            let mut first = ChildGuard::new(
                base_slot_command(&slot_script, &slot_dir, &path_env)
                    .env("SYCH_MAX_SLOTS", "1")
                    .env("SYCH_SLOT_BACKEND", backend)
                    .arg(&parent_with_grandchild)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("spawn first holder"),
            );

            wait_until(
                Duration::from_secs(30),
                || ready.exists(),
                "grandchild ready inside slot",
            );

            let mut second = ChildGuard::new(
                base_slot_command(&slot_script, &slot_dir, &path_env)
                    .env("SYCH_MAX_SLOTS", "1")
                    .env("SYCH_SLOT_BACKEND", backend)
                    .arg(&waiter_cmd)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("spawn second waiter"),
            );
            thread::sleep(Duration::from_millis(60));

            assert!(
                Command::new("kill")
                    .args(["-s", sig, &first.id().to_string()])
                    .status()
                    .expect("send signal")
                    .success()
            );

            assert_eq!(
                first.wait_with_output().status.code(),
                Some(expected_code),
                "unexpected exit code for {sig} under {backend}"
            );
            assert_eq!(second.wait_with_output().status.code(), Some(0));

            let events: Vec<String> = fs::read_to_string(&timeline)
                .expect("read timeline")
                .lines()
                .map(ToOwned::to_owned)
                .collect();
            assert_eq!(
                events,
                vec![
                    "GRANDCHILD_QUIESCED".to_string(),
                    "WAITER_ACQUIRED".to_string()
                ],
                "slot must not release before grandchild quiesces ({sig}, {backend})"
            );
        }
    }
}
