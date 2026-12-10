//! Shared test sandbox, process-guard, and isolated Git helpers for `hooks_and_slots`.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};
use std::thread;
use std::time::{Duration, Instant};
use std::{env, fs};

use crate::common;

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

pub fn tool_on_path(binary: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if let Ok(meta) = fs::metadata(&candidate)
            && meta.is_file()
            && (meta.permissions().mode() & 0o111 != 0)
        {
            return Some(candidate);
        }
    }

    None
}

pub fn install_exec(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("executable parent dir");
    }

    common::write_executable(&path, body);
    path
}

pub fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool, description: &str) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if predicate() {
            return;
        }

        thread::sleep(Duration::from_millis(15));
    }

    assert!(predicate(), "timed out waiting for {description}");
}

pub fn install_repo_copy(dst: &Path) {
    let root = repo_root();
    fs::create_dir_all(dst.join("scripts")).expect("scripts dir");
    fs::create_dir_all(dst.join("web")).expect("web dir");
    fs::copy(root.join("justfile"), dst.join("justfile")).expect("copy justfile");
    let slot_body = fs::read_to_string(root.join("scripts/with-slot")).expect("read with-slot");
    install_exec(&dst.join("scripts"), "with-slot", &slot_body);
    install_exec(
        &dst.join("scripts"),
        "check-gates",
        "#!/usr/bin/env bash\nexit 0\n",
    );
}

pub fn isolated_git_cmd(repo: &Path, home: &Path) -> Command {
    let global_cfg = home.join(".gitconfig");
    if !global_cfg.exists() {
        fs::write(&global_cfg, "").expect("touch isolated .gitconfig");
    }

    let mut cmd = Command::new("git");
    cmd.current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", &global_cfg)
        .env("HK_CONFIG_DIR", home.join(".config/hk"))
        .env("HK_STATE_DIR", home.join(".local/state/hk"))
        .env("HK_CACHE_DIR", home.join(".cache/hk"));
    cmd
}

pub fn isolated_tool_cmd(program: &Path, repo: &Path, home: &Path, path_env: &str) -> Command {
    let global_cfg = home.join(".gitconfig");
    if !global_cfg.exists() {
        fs::write(&global_cfg, "").expect("touch isolated .gitconfig");
    }

    let mut cmd = Command::new(program);
    cmd.current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", global_cfg)
        .env("HK_CONFIG_DIR", home.join(".config/hk"))
        .env("HK_STATE_DIR", home.join(".local/state/hk"))
        .env("HK_CACHE_DIR", home.join(".cache/hk"))
        .env("PATH", path_env);
    cmd
}

pub fn init_git_repo(repo: &Path, home: &Path) {
    fs::create_dir_all(home).expect("sandbox home");
    assert!(
        isolated_git_cmd(repo, home)
            .args(["init", "-q", "-b", "main"])
            .status()
            .expect("git init")
            .success()
    );

    for (k, v) in [
        ("user.name", "Test"),
        ("user.email", "test@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        assert!(
            isolated_git_cmd(repo, home)
                .args(["config", k, v])
                .status()
                .expect("git config")
                .success()
        );
    }
}

pub fn create_two_worktrees(base: &Path) -> (PathBuf, PathBuf) {
    let home = base.join("git-home");
    let wt1 = base.join("wt1");
    let wt2 = base.join("wt2");
    install_repo_copy(&wt1);
    init_git_repo(&wt1, &home);

    assert!(
        isolated_git_cmd(&wt1, &home)
            .args(["add", "."])
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        isolated_git_cmd(&wt1, &home)
            .args(["-c", "commit.gpgsign=false", "commit", "-q", "-m", "init"])
            .status()
            .expect("git commit")
            .success()
    );
    assert!(
        isolated_git_cmd(&wt1, &home)
            .args(["worktree", "add", "-q", "-b", "wt-two"])
            .arg(&wt2)
            .arg("HEAD")
            .status()
            .expect("git worktree add")
            .success()
    );
    (wt1, wt2)
}

pub struct SlotSandbox {
    pub slot_dir: PathBuf,
    pub log_file: PathBuf,
    pub path_env: String,
}

impl SlotSandbox {
    pub fn new(base: &Path) -> Self {
        let slot_dir = base.join("slots");
        let log_file = base.join("events.log");
        let active_dir = base.join("active");
        let bin_dir = base.join("bin");
        fs::create_dir_all(&bin_dir).expect("bin dir");
        fs::create_dir_all(&active_dir).expect("active dir");

        let cargo_script = format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
sub="${{1:-}}"
label="${{FAKE_LABEL:-default}}"
log_file="{log}"
active_dir="{active}"
printf 'CARGO %s %s held=%s slot=%s\n' "$label" "$sub" "${{SYCH_SLOT_HELD:-unset}}" "${{SYCH_SLOT_INDEX:-unset}}" >> "$log_file"
if [[ "$sub" == "fmt" ]] && [[ -n "${{HOLD_IN_LINT_GATE:-}}" ]]; then
    touch "${{HOLD_IN_LINT_GATE}}.entered"
    while [[ ! -f "$HOLD_IN_LINT_GATE" ]]; do
        sleep 0.02
    done
fi
if [[ "$sub" == "test" ]]; then
    marker="$active_dir/$label.$$"
    touch "$marker"
    printf 'ENTER %s\n' "$label" >> "$log_file"
    count="$(find "$active_dir" -maxdepth 1 -type f | wc -l | tr -d ' ')"
    max_allowed="${{EXPECTED_MAX_CONCURRENT:-1}}"
    if ((count > max_allowed)); then
        printf 'OVERLAP count=%s max=%s\n' "$count" "$max_allowed" >> "$log_file"
        rm -f "$marker"
        exit 9
    fi
    sleep "${{FAKE_TEST_HOLD_SECONDS:-0.12}}"
    rm -f "$marker"
    printf 'EXIT %s\n' "$label" >> "$log_file"
fi
exit 0
"#,
            log = log_file.display(),
            active = active_dir.display(),
        );
        install_exec(&bin_dir, "cargo", &cargo_script);

        let pnpm_script = format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
printf 'PNPM %s %s held=%s slot=%s\n' "${{FAKE_LABEL:-default}}" "${{1:-}}" "${{SYCH_SLOT_HELD:-unset}}" "${{SYCH_SLOT_INDEX:-unset}}" >> "{log}"
exit 0
"#,
            log = log_file.display(),
        );
        install_exec(&bin_dir, "pnpm", &pnpm_script);

        for linter in [
            "hk",
            "jactionlint",
            "shellcheck",
            "hadolint",
            "typos",
            "agnix",
            "node",
        ] {
            install_exec(&bin_dir, linter, "#!/usr/bin/env bash\nexit 0\n");
        }

        let inherited = env::var("PATH").unwrap_or_default();
        let path_env = format!("{}:{inherited}", bin_dir.display());
        Self {
            slot_dir,
            log_file,
            path_env,
        }
    }

    pub fn command(&self, program: &Path) -> Command {
        base_slot_command(program, &self.slot_dir, &self.path_env)
    }
}

pub fn base_slot_command(program: &Path, slot_dir: &Path, path_env: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_remove("CI")
        .env_remove("SYCH_NO_LOCK")
        .env_remove("SYCH_MAX_SLOTS")
        .env_remove("SYCH_SLOT_BACKEND")
        .env_remove("SYCH_SLOT_HELD")
        .env_remove("SYCH_SLOT_INDEX")
        .env("SYCH_SLOT_DIR", slot_dir)
        .env("SYCH_SLOT_POLL_SECONDS", "0.02")
        .env("PATH", path_env);
    cmd
}

pub fn available_backends() -> Vec<&'static str> {
    let mut backends = vec!["mkdir"];
    if tool_on_path("flock").is_some() {
        backends.push("flock");
    }

    backends
}

pub struct ChildGuard(Option<Child>);

impl ChildGuard {
    pub fn new(child: Child) -> Self {
        Self(Some(child))
    }

    pub fn id(&self) -> u32 {
        self.0.as_ref().expect("active child").id()
    }

    pub fn wait_with_output(&mut self) -> Output {
        self.0
            .take()
            .expect("active child")
            .wait_with_output()
            .expect("wait child")
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
