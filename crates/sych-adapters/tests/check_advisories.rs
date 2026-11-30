//! Real-entry-path tests for `scripts/check-advisories`: calendar review-date enforcement on
//! `deny.toml` and `osv-scanner.toml`, lockfile coverage, report output and exit-code contracts.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::{env, fs};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

fn run_check(args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let root = repo_root();
    let mut cmd = Command::new(root.join("scripts/check-advisories"));
    cmd.current_dir(&root).args(args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }

    cmd.output().expect("check-advisories executes")
}

fn write_executable(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    fs::write(&path, body).expect("stand-in written");
    let mut perms = fs::metadata(&path).expect("metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).expect("chmod +x");
}

fn setup_fake_scanners(dir: &Path) -> (String, PathBuf) {
    let bin_dir = dir.join("bin");
    fs::create_dir_all(&bin_dir).expect("bin dir");
    let osv_args_log = dir.join("osv-args.txt");
    write_executable(
        &bin_dir,
        "cargo",
        r#"#!/usr/bin/env bash
case "${FAKE_DENY_MODE:-ok}" in
    ok) echo "advisories ok"; exit 0 ;;
    findings) printf 'error[vulnerability]: RUSTSEC-2026-9999\nadvisories FAILED\n'; exit 1 ;;
    broken) echo "failed to fetch advisory-db" >&2; exit 1 ;;
esac
"#,
    );
    write_executable(
        &bin_dir,
        "osv-scanner",
        &format!(
            r#"#!/usr/bin/env bash
printf '%s\n' "$@" > "{}"
case "${{FAKE_OSV_MODE:-ok}}" in
    ok) echo "No issues found"; exit 0 ;;
    findings) echo "GHSA-9999-9999-9999 found in lockfile"; exit 1 ;;
    broken) echo "toml config parse failure" >&2; exit 127 ;;
esac
"#,
            osv_args_log.display()
        ),
    );
    let inherited = env::var("PATH").unwrap_or_default();
    (format!("{}:{inherited}", bin_dir.display()), osv_args_log)
}

#[test]
fn committed_advisory_configs_pass_review_date_validation() {
    let out = run_check(&["--check-dates-only", "--today", "2026-11-30"], &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn future_suppression_review_dates_pass_validation() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let deny = tmp.path().join("deny.toml");
    let osv = tmp.path().join("osv-scanner.toml");
    fs::write(
        &deny,
        "[advisories]\nversion = 2\nignore = [\n  { id = \"RUSTSEC-2026-0001\", \
         reason = \"Filed upstream on 2026-11-20; review-by: 2027-01-15: waiting on release\" },\n]\n",
    )
    .expect("deny.toml");
    fs::write(
        &osv,
        "[[IgnoredVulns]]\nid = \"GHSA-0000-0000-0001\"\neffectiveUntil = 2027-01-15\n\
         reason = \"Waiting on upstream release.\"\n\n\
         [[IgnoredVulns]]\nid = \"GHSA-0000-0000-0002\"\nignoreUntil = 2027-02-01\n\
         reason = \"Legacy field still validated.\"\n\n\
         [[PackageOverrides]]\nname = \"example-pkg\"\nignore = true\n\
         effectiveUntil = 2027-03-01\nreason = \"Temporary override.\"\n\n\
         [[PackageOverrides]]\nname = \"vuln-subtable-pkg\"\neffectiveUntil = 2027-03-15\n\
         reason = \"Scoped vulnerability override.\"\n[PackageOverrides.vulnerability]\nignore = true\n\n\
         [[PackageOverrides]]\nname = \"license-only-pkg\"\n[PackageOverrides.license]\noverride = [\"MIT\"]\n",
    )
    .expect("osv-scanner.toml");

    let out = run_check(
        &[
            "--check-dates-only",
            "--today",
            "2026-11-30",
            "--deny-config",
            deny.to_str().expect("utf-8"),
            "--osv-config",
            osv.to_str().expect("utf-8"),
        ],
        &[],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn invalid_deny_suppressions_exit_two() {
    let cases = [
        (
            "bare string",
            "[advisories]\nignore = [\"RUSTSEC-2026-0001\"]\n",
            "must be a table",
        ),
        (
            "missing id",
            "[advisories]\nignore = [{ reason = \"review-by: 2027-01-15: waiting\" }]\n",
            "missing id",
        ),
        (
            "missing review-by tag",
            "[advisories]\nignore = [{ id = \"RUSTSEC-2026-0001\", reason = \"2027-01-15 waiting\" }]\n",
            "must include 'review-by: YYYY-MM-DD'",
        ),
        (
            "missing explanation",
            "[advisories]\nignore = [{ id = \"RUSTSEC-2026-0001\", reason = \"review-by: 2027-01-15\" }]\n",
            "must include an explanation",
        ),
        (
            "invalid calendar date",
            "[advisories]\nignore = [{ id = \"RUSTSEC-2026-0001\", reason = \"review-by: 2027-02-30: waiting\" }]\n",
            "invalid calendar review date",
        ),
        (
            "same-day date expired",
            "[advisories]\nignore = [{ id = \"RUSTSEC-2026-0001\", reason = \"review-by: 2026-11-30: due today\" }]\n",
            "has expired",
        ),
        (
            "past date expired",
            "[advisories]\nignore = [{ id = \"RUSTSEC-2026-0001\", reason = \"review-by: 2026-11-29: overdue\" }]\n",
            "has expired",
        ),
    ];

    let tmp = tempfile::tempdir().expect("tempdir");
    let clean_osv = tmp.path().join("clean-osv.toml");
    fs::write(&clean_osv, "").expect("clean osv");

    for (label, content, expected_err) in cases {
        let deny = tmp.path().join("bad-deny.toml");
        fs::write(&deny, content).expect("bad deny");
        let out = run_check(
            &[
                "--check-dates-only",
                "--today",
                "2026-11-30",
                "--deny-config",
                deny.to_str().expect("utf-8"),
                "--osv-config",
                clean_osv.to_str().expect("utf-8"),
            ],
            &[],
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{label}: stderr={stderr}");
        assert!(
            stderr.contains(expected_err),
            "{label}: expected {expected_err:?} in {stderr:?}"
        );
    }
}

#[test]
fn invalid_osv_suppressions_exit_two() {
    let cases = [
        (
            "missing effectiveUntil and ignoreUntil",
            "[[IgnoredVulns]]\nid = \"GHSA-1\"\nreason = \"waiting\"\n",
            "missing effectiveUntil",
        ),
        (
            "quoted string date rejected",
            "[[IgnoredVulns]]\nid = \"GHSA-1\"\neffectiveUntil = \"2027-01-15\"\nreason = \"waiting\"\n",
            "must be an unquoted TOML date",
        ),
        (
            "missing reason",
            "[[IgnoredVulns]]\nid = \"GHSA-1\"\neffectiveUntil = 2027-01-15\n",
            "missing non-empty reason",
        ),
        (
            "expired effectiveUntil",
            "[[IgnoredVulns]]\nid = \"GHSA-1\"\neffectiveUntil = 2026-11-30\nreason = \"due today\"\n",
            "has expired",
        ),
        (
            "expired PackageOverrides ignore",
            "[[PackageOverrides]]\nname = \"pkg\"\nignore = true\neffectiveUntil = 2026-10-01\nreason = \"old\"\n",
            "has expired",
        ),
        (
            "non-table PackageOverrides entry",
            "PackageOverrides = [\"not-a-table\"]\n",
            "PackageOverrides[0]: expected table entry",
        ),
        (
            "non-table PackageOverrides.vulnerability",
            "[[PackageOverrides]]\nname = \"pkg\"\nvulnerability = \"bad\"\n",
            "PackageOverrides[0].vulnerability: expected table entry",
        ),
        (
            "PackageOverrides.vulnerability.ignore missing review date",
            "[[PackageOverrides]]\nname = \"pkg\"\nreason = \"waiting\"\n[PackageOverrides.vulnerability]\nignore = true\n",
            "missing effectiveUntil",
        ),
        (
            "PackageOverrides.vulnerability.ignore missing name and reason",
            "[[PackageOverrides]]\neffectiveUntil = 2027-02-01\n[PackageOverrides.vulnerability]\nignore = true\n",
            "missing name",
        ),
        (
            "PackageOverrides.vulnerability.ignore expired date",
            "[[PackageOverrides]]\nname = \"pkg\"\neffectiveUntil = 2026-10-01\nreason = \"old\"\n[PackageOverrides.vulnerability]\nignore = true\n",
            "has expired",
        ),
    ];

    let tmp = tempfile::tempdir().expect("tempdir");
    let clean_deny = tmp.path().join("clean-deny.toml");
    fs::write(&clean_deny, "[advisories]\nversion = 2\nignore = []\n").expect("clean deny");

    for (label, content, expected_err) in cases {
        let osv = tmp.path().join("bad-osv.toml");
        fs::write(&osv, content).expect("bad osv");
        let out = run_check(
            &[
                "--check-dates-only",
                "--today",
                "2026-11-30",
                "--deny-config",
                clean_deny.to_str().expect("utf-8"),
                "--osv-config",
                osv.to_str().expect("utf-8"),
            ],
            &[],
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{label}: stderr={stderr}");
        assert!(
            stderr.contains(expected_err),
            "{label}: expected {expected_err:?} in {stderr:?}"
        );
    }
}

#[test]
fn scan_reports_clean_runs_and_advisory_findings() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (test_path, osv_args_log) = setup_fake_scanners(tmp.path());
    let report = tmp.path().join("report.md");

    let clean = run_check(
        &[
            "--today",
            "2026-11-30",
            "--report-file",
            report.to_str().expect("utf-8"),
        ],
        &[("PATH", &test_path)],
    );
    assert_eq!(
        clean.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&clean.stderr)
    );
    let recorded_args = fs::read_to_string(&osv_args_log).expect("osv args recorded");
    for lockfile in [
        "--lockfile=Cargo.lock",
        "--lockfile=web/pnpm-lock.yaml",
        "--lockfile=site/package-lock.json",
        "--lockfile=crates/sych-adapters/src/tools/npm/scip-typescript/pnpm-lock.yaml",
    ] {
        assert!(
            recorded_args.lines().any(|l| l == lockfile),
            "missing {lockfile} in {recorded_args:?}"
        );
    }
    let clean_report = fs::read_to_string(&report).expect("clean report");
    assert!(clean_report.contains("`cargo deny check advisories`: **clean**"));
    assert!(clean_report.contains("`osv-scanner scan source` (4 lockfiles): **clean**"));

    let findings = run_check(
        &[
            "--today",
            "2026-11-30",
            "--report-file",
            report.to_str().expect("utf-8"),
        ],
        &[
            ("PATH", &test_path),
            ("FAKE_DENY_MODE", "findings"),
            ("FAKE_OSV_MODE", "findings"),
        ],
    );
    assert_eq!(findings.status.code(), Some(1));
    let findings_report = fs::read_to_string(&report).expect("findings report");
    assert!(findings_report.contains("RUSTSEC-2026-9999"));
    assert!(findings_report.contains("GHSA-9999-9999-9999"));
}

#[test]
fn scan_exits_two_on_tool_or_lockfile_errors() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (test_path, _) = setup_fake_scanners(tmp.path());

    let broken_deny = run_check(
        &["--today", "2026-11-30"],
        &[("PATH", &test_path), ("FAKE_DENY_MODE", "broken")],
    );
    assert_eq!(broken_deny.status.code(), Some(2));

    let broken_osv = run_check(
        &["--today", "2026-11-30"],
        &[("PATH", &test_path), ("FAKE_OSV_MODE", "broken")],
    );
    assert_eq!(broken_osv.status.code(), Some(2));

    let empty_repo = tempfile::tempdir().expect("empty repo");
    fs::write(
        empty_repo.path().join("deny.toml"),
        "[advisories]\nversion = 2\nignore = []\n",
    )
    .expect("deny");
    let missing_lockfile = run_check(
        &["--today", "2026-11-30"],
        &[
            ("PATH", &test_path),
            ("SYCH_REPO_ROOT", empty_repo.path().to_str().expect("utf-8")),
        ],
    );
    assert_eq!(missing_lockfile.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&missing_lockfile.stderr).contains("missing lockfile"),
        "stderr: {}",
        String::from_utf8_lossy(&missing_lockfile.stderr)
    );
}
