//! End-to-end CLI verification that `squawk`, `vacuum`, and `oasdiff` tool/parse failures
//! surface `LINT_UNAVAILABLE` gaps and keep coverage `PARTIAL` under `--models fake`.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::{env, fs};

use serde_json::Value;
use sych_adapters::tools::sole_pinned;
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git");
    assert!(out.status.success(), "git {args:?} failed");
}

fn install_broken_linters(tools_dir: &Path) {
    let target = format!("{}-{}", env::consts::ARCH, env::consts::OS);
    let sh = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|p| p.join("sh"))
        .find(|p| p.is_file())
        .expect("sh on PATH");
    for name in ["sqruff", "squawk", "vacuum", "oasdiff"] {
        let version = &sole_pinned(name).expect("pinned").version;
        let bin = tools_dir.join(name).join(version).join(&target).join(name);
        fs::create_dir_all(bin.parent().expect("parent")).expect("mkdir");
        fs::write(
            &bin,
            format!(
                "#!{}\nprintf 'not-json'\nprintf 'broken tool' >&2\nexit 2\n",
                sh.display()
            ),
        )
        .expect("write stand-in");
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
}

#[test]
fn lint_failures_surface_lint_unavailable_under_models_fake() {
    let (repo_dir, data) = (TempDir::new().expect("repo"), TempDir::new().expect("data"));
    fs::create_dir(data.path().join(".sych-data")).expect("mkdir .sych-data");
    let migrated = Command::new(env!("CARGO_BIN_EXE_sych"))
        .current_dir(data.path())
        .env("XDG_CONFIG_HOME", data.path().join("user-config"))
        .env("XDG_DATA_HOME", data.path().join("user-data"))
        .args(["db", "migrate"])
        .status()
        .expect("db migrate");
    assert_eq!(migrated.code(), Some(0));

    let d = repo_dir.path();
    git(d, &["init", "-q", "-b", "main"]);
    fs::create_dir_all(d.join("migrations")).expect("mkdir migrations");
    fs::create_dir_all(d.join("api")).expect("mkdir api");
    fs::write(
        d.join("migrations/001.sql"),
        "CREATE TABLE users (id BIGINT PRIMARY KEY);\n",
    )
    .expect("write base sql");
    fs::write(
        d.join("api/users.yaml"),
        "openapi: 3.0.3\ninfo:\n  title: Users\n  version: 1.0.0\npaths:\n  /users:\n    get:\n      responses:\n        '200':\n          description: ok\n",
    )
    .expect("write base spec");
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "base"]);
    git(d, &["branch", "target"]);

    fs::write(
        d.join("migrations/001.sql"),
        "CREATE TABLE users (id BIGINT PRIMARY KEY);\nCREATE INDEX idx_users ON users (id);\n",
    )
    .expect("write head sql");
    fs::write(
        d.join("api/users.yaml"),
        "openapi: 3.0.3\ninfo:\n  title: Users\n  version: 1.0.0\npaths: {}\n",
    )
    .expect("write head spec");
    git(d, &["commit", "-q", "-am", "head"]);

    let tools_dir = data.path().join("fake-tools");
    install_broken_linters(&tools_dir);

    let out = Command::new(env!("CARGO_BIN_EXE_sych"))
        .current_dir(data.path())
        .env("XDG_CONFIG_HOME", data.path().join("user-config"))
        .env("XDG_DATA_HOME", data.path().join("user-data"))
        .env("SYCH_TOOLS_DIR", &tools_dir)
        .args([
            "review",
            "--repo",
            d.to_str().expect("utf8"),
            "--base",
            "target",
            "--models",
            "fake",
            "--semantic",
            "on",
            "--exit-policy",
            "strict",
            "--format",
            "json",
        ])
        .output()
        .expect("run sych");
    assert_eq!(
        out.status.code(),
        Some(11),
        "strict --models fake exits 11 (incomplete) on LINT_UNAVAILABLE: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).expect("json stdout");
    assert_eq!(report["review_result"]["coverage"], "PARTIAL");
    let gaps: Vec<&str> = report["review_result"]["unresolved_questions"]
        .as_array()
        .expect("unresolved_questions")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for expected in [
        "LINT_UNAVAILABLE: squawk for migrations/001.sql:",
        "LINT_UNAVAILABLE: vacuum for api/users.yaml:",
        "LINT_UNAVAILABLE: oasdiff for api/users.yaml:",
    ] {
        assert!(
            gaps.iter().any(|g| g.starts_with(expected)),
            "missing `{expected}` in {gaps:?}"
        );
    }
}
