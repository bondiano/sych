//! `sych setup` without a terminal: every answer comes from flags, the user config lands under
//! `XDG_CONFIG_HOME`, and the one-call check goes to a loopback stand-in of the model.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;

mod fake_model;

const PLANTED: &str = "planted-secret-4b1d-value";

/// `sych` with the user config and data directories inside `home`, and no provider keys but
/// `envs`.
fn sych(home: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sych"));
    cmd.current_dir(home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"));
    for name in [
        "SYCH_OPENROUTER_API_KEY",
        "SYCH_OPENCODE_GO_KEY",
        "SYCH_CHATGPT_CONNECTION",
        "SYCH_GLM_CODING_PLAN_KEY",
        "SYCH_PI_BINARY",
    ] {
        cmd.env_remove(name);
    }
    cmd.args(args).envs(envs.iter().copied());
    cmd.output().expect("sych")
}

fn config(home: &Path) -> PathBuf {
    home.join("config/sych/sych.yaml")
}

fn ok(out: &Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{stderr}");
    stderr
}

fn validates(home: &Path) {
    let path = config(home);
    let out = sych(
        home,
        &[
            "config",
            "validate",
            "--config",
            path.to_str().expect("utf-8"),
        ],
        &[],
    );
    ok(&out);
}

/// Every file under `dir`.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found
}

fn git(repo: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git");
    assert!(out.status.success(), "git {args:?}");
}

/// A repository whose `feat` branch adds one file to `main`.
fn repo(home: &Path) -> PathBuf {
    let repo = home.join("repo");
    fs::create_dir_all(&repo).expect("repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("a.py"), "def a():\n    return 1\n").expect("write");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "base"]);
    git(&repo, &["checkout", "-qb", "feat"]);
    fs::write(repo.join("b.py"), "def b():\n    return 2\n").expect("write");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "change"]);
    repo
}

#[test]
fn openrouter_setup_writes_a_valid_config_that_a_bare_review_uses() {
    let home = TempDir::new().expect("tempdir");
    let home = home.path();
    let setup = [
        "setup",
        "--provider",
        "openrouter",
        "--key-env",
        "SYCH_OPENROUTER_API_KEY",
        "--yes",
    ];
    // The key is unset, so the check is skipped and the variable named.
    let stderr = ok(&sych(home, &setup, &[]));
    assert!(stderr.contains("set SYCH_OPENROUTER_API_KEY"), "{stderr}");
    assert!(stderr.contains("--probe-model openrouter"), "{stderr}");
    validates(home);
    let prices: Value =
        serde_json::from_slice(&fs::read(home.join("config/sych/prices.json")).expect("prices"))
            .expect("json");
    assert_eq!(
        prices["prices"]["deepseek/deepseek-v4.1-flash"]["input_per_mtok"],
        300_000
    );

    let repo = repo(home);
    let mut review = Command::new(env!("CARGO_BIN_EXE_sych"));
    let out = review
        .current_dir(&repo)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("SYCH_OPENROUTER_API_KEY", PLANTED)
        .args(["review", "--base", "main", "--semantic", "off"])
        .args(["--estimate", "--format", "json"])
        .output()
        .expect("sych");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let estimate: Value = serde_json::from_slice(&out.stdout).expect("estimate");
    assert_eq!(estimate["routes"][0]["profile"], "openrouter");
    assert_eq!(
        estimate["routes"][0]["model"],
        "deepseek/deepseek-v4.1-flash"
    );
}

#[test]
fn a_local_server_gets_a_zero_card_and_the_check_reaches_it_without_leaking_the_key() {
    let model = fake_model::start_with(|_, _| json!({ "echo": "owl-probe" }));
    let home = TempDir::new().expect("tempdir");
    let home = home.path();
    let out = sych(
        home,
        &[
            "setup",
            "--provider",
            "local",
            "--endpoint",
            &model.endpoint,
            "--model",
            "qwen3-coder",
            "--key-env",
            "SYCH_TEST_LOCAL_KEY",
            "--yes",
        ],
        &[("SYCH_TEST_LOCAL_KEY", PLANTED)],
    );
    let stderr = ok(&out);
    assert!(stderr.contains("one model call"), "{stderr}");
    let report: Value = serde_json::from_slice(&out.stdout).expect("probe report");
    assert_eq!(report["valid"], true);
    assert_eq!(report["route"]["adapter"], "openai_compatible");
    assert_eq!(report["attempts"][0]["charge"], 0);
    assert_eq!(model.calls().len(), 1);
    validates(home);
    let prices: Value =
        serde_json::from_slice(&fs::read(home.join("config/sych/prices.json")).expect("prices"))
            .expect("json");
    assert_eq!(
        prices["prices"]["qwen3-coder"],
        json!({ "input_per_mtok": 0, "output_per_mtok": 0 })
    );
    // The check is in the store a bare review uses, not next to the config.
    assert!(home.join("data/sych/sych.db").exists());
    assert!(!home.join("config/sych/.sych-data").exists());
    for file in files(home) {
        let bytes = fs::read(&file).expect("read");
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains(PLANTED), "{} holds the key", file.display());
    }
}

#[test]
fn an_existing_config_is_kept_without_force_and_backed_up_with_it() {
    let model = fake_model::start_with(|_, _| json!({ "echo": "owl-probe" }));
    let home = TempDir::new().expect("tempdir");
    let home = home.path();
    ok(&sych(home, &["setup", "--provider", "openrouter"], &[]));
    let first = fs::read_to_string(config(home)).expect("config");

    let local = [
        "setup",
        "--provider",
        "local",
        "--endpoint",
        &model.endpoint,
        "--model",
        "qwen3-coder",
        "--yes",
    ];
    let refused = sych(home, &local, &[]);
    assert_eq!(refused.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--force"));
    assert_eq!(fs::read_to_string(config(home)).expect("config"), first);

    // A local server without a key: no `api_key_env`, and the check still answers.
    let out = sych(home, &[&local[..], &["--force"]].concat(), &[]);
    ok(&out);
    let report: Value = serde_json::from_slice(&out.stdout).expect("probe report");
    assert_eq!(report["valid"], true);
    let written = fs::read_to_string(config(home)).expect("config");
    assert!(written.contains("adapter: openai_compatible"), "{written}");
    assert!(!written.contains("api_key_env"), "{written}");
    let backups: Vec<String> = files(&home.join("config/sych"))
        .iter()
        .filter_map(|p| p.file_name()?.to_str().map(str::to_owned))
        .filter(|name| name.contains(".bak-"))
        .collect();
    assert_eq!(backups.len(), 2, "{backups:?}");
    let backup = backups
        .iter()
        .find(|n| n.starts_with("sych.yaml.bak-"))
        .expect("config backup");
    assert_eq!(
        fs::read_to_string(home.join("config/sych").join(backup)).expect("backup"),
        first
    );
}

#[test]
fn subscriptions_get_a_fee_and_confirmed_overage_and_need_no_catalog() {
    for (provider, extra) in [
        ("opencode-go", &[][..]),
        ("glm", &["--model", "glm-5.1"][..]),
        ("chatgpt", &["--model", "gpt-6"][..]),
    ] {
        let home = TempDir::new().expect("tempdir");
        let home = home.path();
        let args = [
            &["setup", "--provider", provider, "--monthly-fee", "10000000"][..],
            extra,
        ]
        .concat();
        if provider != "chatgpt" {
            // Without a terminal, --yes is the confirmation that extra usage is off.
            let refused = sych(home, &args, &[]);
            assert_eq!(refused.status.code(), Some(2), "{provider}");
        }

        ok(&sych(home, &[&args[..], &["--yes"]].concat(), &[]));
        validates(home);
        let written = fs::read_to_string(config(home)).expect("config");
        assert!(written.contains("amount_micro_usd: 10000000"), "{written}");
        assert_eq!(
            written.contains("overage_disabled: true"),
            provider != "chatgpt"
        );
        assert!(!home.join("config/sych/prices.json").exists());
    }
}

#[test]
fn missing_answers_without_a_terminal_are_usage_errors() {
    let home = TempDir::new().expect("tempdir");
    let home = home.path();
    for (args, flag) in [
        (&["setup"][..], "--provider"),
        (&["setup", "--provider", "local"][..], "--endpoint"),
        (
            &["setup", "--provider", "openrouter", "--model", "x/unknown"][..],
            "--upstream",
        ),
        (
            &[
                "setup",
                "--provider",
                "openrouter",
                "--model",
                "x/unknown",
                "--upstream",
                "x",
            ][..],
            "--input-price",
        ),
        (
            &[
                "setup",
                "--provider",
                "local",
                "--endpoint",
                "http://192.0.2.1/v1",
                "--model",
                "m",
            ][..],
            "loopback",
        ),
    ] {
        let out = sych(home, args, &[]);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(flag), "{args:?}: {stderr}");
    }
    assert!(!config(home).exists());
}
