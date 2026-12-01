//! Real-entry-path tests for `mise.toml`, `hk.pkl`, `just setup`, `hk check`, and `pre-commit` /
//! `pre-push` Git hooks across all 8 configured linters.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use std::{env, fs};

use crate::support::{
    init_git_repo, install_exec, install_repo_copy, isolated_git_cmd, isolated_tool_cmd, repo_root,
    tool_on_path,
};

#[test]
fn committed_hk_and_mise_configs_validate_check_mode_and_pre_push_plan() {
    let root = repo_root();
    let mise_toml = fs::read_to_string(root.join("mise.toml")).expect("read mise.toml");
    assert!(
        mise_toml.contains("hk") && mise_toml.contains("2.14.0"),
        "mise.toml must pin hk"
    );

    let hk_pkl = fs::read_to_string(root.join("hk.pkl")).expect("read hk.pkl");
    for required_step in [
        "[\"rustfmt\"]",
        "[\"sych-style\"]",
        "[\"typos\"]",
        "[\"jactionlint\"]",
        "[\"shellcheck\"]",
        "[\"hadolint\"]",
        "[\"agnix\"]",
        "[\"oxlint\"]",
        "[\"pre-commit\"]",
        "[\"pre-push\"]",
        "\"just\", \"check\"",
    ] {
        assert!(
            hk_pkl.contains(required_step),
            "hk.pkl missing expected entry: {required_step}"
        );
    }

    let hk = tool_on_path("hk").expect("hk installed in dev/CI toolchain");
    let tmp = tempfile::tempdir().expect("tempdir");
    let hk_cfg = tmp.path().join("hk-cfg");

    let validate = Command::new(&hk)
        .arg("validate")
        .current_dir(&root)
        .env("HK_CONFIG_DIR", &hk_cfg)
        .output()
        .expect("hk validate on repo root");
    assert_eq!(
        validate.status.code(),
        Some(0),
        "hk validate failed: {}",
        String::from_utf8_lossy(&validate.stderr)
    );

    let pre_commit_plan = Command::new(&hk)
        .args(["run", "pre-commit", "--all", "--plan", "--json"])
        .current_dir(&root)
        .env("HK_CONFIG_DIR", &hk_cfg)
        .output()
        .expect("hk run pre-commit --plan --json");
    assert_eq!(pre_commit_plan.status.code(), Some(0));
    let plan_json = String::from_utf8_lossy(&pre_commit_plan.stdout);
    assert!(
        plan_json.contains("\"runType\": \"check\"") || plan_json.contains("\"runType\":\"check\""),
        "pre-commit must run in check mode rather than mutating files: {plan_json}"
    );

    let pre_push_plan = Command::new(&hk)
        .args(["run", "pre-push", "--plan"])
        .current_dir(&root)
        .env("HK_CONFIG_DIR", &hk_cfg)
        .output()
        .expect("hk run pre-push --plan");
    assert_eq!(pre_push_plan.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&pre_push_plan.stdout).contains("just-check"),
        "pre-push plan must run just-check"
    );
}

fn populate_eight_step_fixture(repo: &Path, bin_dir: &Path) -> String {
    let root = repo_root();
    install_repo_copy(repo);
    for file in ["hk.pkl", "_typos.toml", "rustfmt.toml", "Dockerfile"] {
        fs::copy(root.join(file), repo.join(file)).expect("copy config file");
    }

    fs::write(
        repo.join("AGENTS.md"),
        "# Rules for agents\n\nBefore pushing, run `just check` via [justfile](justfile).\n",
    )
    .expect("write fixture AGENTS.md");

    fs::create_dir_all(repo.join(".github/workflows")).expect("workflows dir");
    fs::copy(
        root.join(".github/workflows/ci.yml"),
        repo.join(".github/workflows/ci.yml"),
    )
    .expect("copy ci.yml");

    fs::create_dir_all(repo.join("crates/demo/src")).expect("crates/demo/src");
    fs::write(
        repo.join("crates/demo/src/lib.rs"),
        "pub mod unstaged;\n\npub fn check(flag: bool) -> u8 {\n    if flag {\n        return 1;\n    }\n\n    0\n}\n",
    )
    .expect("write lib.rs");
    // Unstaged broken child module proves `rustfmt` stdin check does not chase `mod` on disk.
    fs::write(
        repo.join("crates/demo/src/unstaged.rs"),
        "pub fn broken( { syntax_error }\n",
    )
    .expect("write unstaged broken rs");

    fs::create_dir_all(repo.join("web/src")).expect("web/src");
    fs::copy(
        root.join("web/.oxlintrc.json"),
        repo.join("web/.oxlintrc.json"),
    )
    .expect("copy .oxlintrc.json");
    fs::write(repo.join("web/src/sample.ts"), "export const ok = 1;\n").expect("write sample.ts");
    let real_oxlint = root.join("web/node_modules/.bin/oxlint");
    let pnpm_shim = if real_oxlint.exists() {
        format!(
            "#!/usr/bin/env bash\nshift 2\nexec \"{}\" \"$@\"\n",
            real_oxlint.display()
        )
    } else {
        "#!/usr/bin/env bash\nexit 0\n".to_owned()
    };
    install_exec(bin_dir, "pnpm", &pnpm_shim);

    install_exec(
        bin_dir,
        "cargo",
        "#!/usr/bin/env bash\nfor f in \"$@\"; do [[ -f \"$f\" ]] && grep -q 'MISSING_BLANK' \"$f\" && exit 1; done\nexit 0\n",
    );
    let inherited = env::var("PATH").unwrap_or_default();
    format!("{}:{inherited}", bin_dir.display())
}

fn head_oid(repo: &Path, home: &Path) -> String {
    let out = isolated_git_cmd(repo, home)
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("git rev-parse HEAD");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn just_setup_installs_hooks_and_git_commit_plus_hk_check_run_all_eight_steps() {
    let hk = tool_on_path("hk").expect("hk installed in dev/CI toolchain");
    let just = tool_on_path("just").expect("just installed in dev/CI toolchain");

    let tmp = tempfile::tempdir().expect("tempdir");
    let sandbox_home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    let path_env = populate_eight_step_fixture(&repo, &tmp.path().join("bin"));
    init_git_repo(&repo, &sandbox_home);

    let setup_out = isolated_tool_cmd(&just, &repo, &sandbox_home, &path_env)
        .arg("setup")
        .output()
        .expect("run just setup");
    assert_eq!(setup_out.status.code(), Some(0));

    assert!(
        isolated_git_cmd(&repo, &sandbox_home)
            .args([
                "add",
                "hk.pkl",
                "justfile",
                "_typos.toml",
                "rustfmt.toml",
                "Dockerfile",
                "AGENTS.md",
                ".github/workflows/ci.yml",
                "scripts/with-slot",
                "crates/demo/src/lib.rs",
                "web/src/sample.ts",
            ])
            .status()
            .expect("git add clean files")
            .success()
    );

    let started = Instant::now();
    let check_out = isolated_tool_cmd(&hk, &repo, &sandbox_home, &path_env)
        .args(["check", "--staged", "--safe"])
        .output()
        .expect("hk check staged");
    assert_eq!(
        check_out.status.code(),
        Some(0),
        "hk check failed:\n{}\n{}",
        String::from_utf8_lossy(&check_out.stdout),
        String::from_utf8_lossy(&check_out.stderr)
    );
    assert!(started.elapsed() < Duration::from_secs(30));

    let commit_clean = isolated_git_cmd(&repo, &sandbox_home)
        .env("PATH", &path_env)
        .args(["commit", "-q", "-m", "feat: clean initial commit"])
        .output()
        .expect("git commit clean");
    assert_eq!(
        commit_clean.status.code(),
        Some(0),
        "pre-commit hook rejected clean staged commit:\n{}",
        String::from_utf8_lossy(&commit_clean.stderr)
    );
    let head_before = head_oid(&repo, &sandbox_home);

    fs::remove_file(repo.join("crates/demo/src/unstaged.rs")).expect("remove unstaged.rs");
    fs::write(
        repo.join("notes.md"),
        concat!("Routine ", "maintain", "ance note.\n"),
    )
    .expect("write planted typo");
    assert!(
        isolated_git_cmd(&repo, &sandbox_home)
            .args(["add", "notes.md"])
            .status()
            .expect("git add typo")
            .success()
    );

    let bare_hk_check = isolated_tool_cmd(&hk, &repo, &sandbox_home, &path_env)
        .arg("check")
        .output()
        .expect("bare hk check on planted typo");
    assert_ne!(bare_hk_check.status.code(), Some(0));

    let commit_bad = isolated_git_cmd(&repo, &sandbox_home)
        .env("PATH", &path_env)
        .args(["commit", "-q", "-m", "feat: should be blocked"])
        .output()
        .expect("git commit bad");
    assert_ne!(commit_bad.status.code(), Some(0));
    assert_eq!(head_before, head_oid(&repo, &sandbox_home));
}
