//! Repository fixtures, personal config, fake `gh` CLI and secret-leak assertions.

use std::env;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

const RULES_YAML: &str = r#"schema_version: 1
rules:
  - id: EFFECT-01
    version: 1
    title: "Order keeps transactional event"
    kind: invariant
    required: true
    severity_on_violation: high
    owner: backend
    applies_to:
      paths: ["backend/orders/**"]
    statement: A stored order publishes order-created inside the transaction.
    acceptance:
      evidence_kinds: ["source"]
      criteria: ["Commit boundary is identified."]
"#;

const BASE_GO: &str = "package orders\n\nfunc Save(o Order) error {\n\treturn tx(o)\n}\n";
const HEAD_GO: &str =
    "package orders\n\nfunc Save(o Order) error {\n\tgo publish(o)\n\treturn nil\n}\n";
const SECOND_HEAD_GO: &str =
    "package orders\n\nfunc Save(o Order) error {\n\tgo publishAsync(o)\n\treturn nil\n}\n";

pub fn git_cmd(dir: &Path, args: &[&str]) -> Output {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

pub fn git_stdout(dir: &Path, args: &[&str]) -> String {
    String::from_utf8(git_cmd(dir, args).stdout)
        .expect("utf-8 git output")
        .trim()
        .to_owned()
}

pub struct RepoFixture {
    _dir: TempDir,
    pub bare_repo: PathBuf,
    pub work_repo: PathBuf,
    pub base_sha: String,
    pub release_sha: String,
    pub head_sha: String,
    pub second_head_sha: String,
}

pub fn create_repo_fixture() -> RepoFixture {
    let dir = TempDir::new().expect("tempdir");
    let git_root = dir.path().join("git-root");
    let bare_repo = git_root.join("acme/shop.git");
    fs::create_dir_all(&bare_repo).expect("mkdir bare");
    git_cmd(&bare_repo, &["init", "--bare", "-q", "-b", "main"]);
    git_cmd(
        &bare_repo,
        &["config", "uploadpack.allowReachableSHA1InWant", "true"],
    );
    git_cmd(
        &bare_repo,
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    );

    let work_repo = dir.path().join("author-work");
    fs::create_dir_all(&work_repo).expect("mkdir work");
    git_cmd(&work_repo, &["init", "-q", "-b", "main"]);
    fs::create_dir_all(work_repo.join(".sych")).expect("mkdir .sych");
    fs::create_dir_all(work_repo.join("backend/orders")).expect("mkdir orders");
    fs::write(work_repo.join(".sych/rules.yaml"), RULES_YAML).expect("write rules");
    fs::write(work_repo.join("backend/orders/store.go"), BASE_GO).expect("write base");
    fs::write(
        work_repo.join("backend/orders/baseline.txt"),
        "shared baseline content already in local clone\n".repeat(40),
    )
    .expect("write baseline");
    git_cmd(&work_repo, &["add", "-A"]);
    git_cmd(&work_repo, &["commit", "-qm", "base commit"]);
    let base_sha = git_stdout(&work_repo, &["rev-parse", "HEAD"]);

    git_cmd(&work_repo, &["checkout", "-qb", "release"]);
    fs::write(work_repo.join("RELEASE.md"), "1.0\n").expect("write release");
    git_cmd(&work_repo, &["add", "RELEASE.md"]);
    git_cmd(&work_repo, &["commit", "-qm", "release commit"]);
    let release_sha = git_stdout(&work_repo, &["rev-parse", "HEAD"]);

    git_cmd(
        &work_repo,
        &["checkout", "-qb", "feat/nested/branch", "main"],
    );
    fs::write(work_repo.join("backend/orders/store.go"), HEAD_GO).expect("write head");
    git_cmd(&work_repo, &["commit", "-qam", "commit msg not pr body"]);
    let head_sha = git_stdout(&work_repo, &["rev-parse", "HEAD"]);

    git_cmd(&work_repo, &["checkout", "-qb", "pr-8-branch", "main"]);
    fs::write(work_repo.join("backend/orders/store.go"), SECOND_HEAD_GO).expect("write second");
    git_cmd(&work_repo, &["commit", "-qam", "second pr head"]);
    let second_head_sha = git_stdout(&work_repo, &["rev-parse", "HEAD"]);

    let bare_str = bare_repo.to_str().expect("utf-8");
    git_cmd(
        &work_repo,
        &[
            "push",
            "-q",
            bare_str,
            "main:refs/heads/main",
            "release:refs/heads/release",
            "feat/nested/branch:refs/heads/feat/nested/branch",
            "feat/nested/branch:refs/pull/7/head",
            "pr-8-branch:refs/pull/8/head",
        ],
    );

    RepoFixture {
        _dir: dir,
        bare_repo,
        work_repo,
        base_sha,
        release_sha,
        head_sha,
        second_head_sha,
    }
}

pub fn fixture_git_root(fixture: &RepoFixture) -> PathBuf {
    fixture
        .bare_repo
        .parent()
        .and_then(Path::parent)
        .expect("git-root parent")
        .to_path_buf()
}

pub fn write_personal_config(dir: &Path, port: u16, with_execution: bool) -> PathBuf {
    fs::write(
        dir.join("prices.json"),
        r#"{"schema_version":1,"revision":"test","prices":{"fixture/test-model":{"input_per_mtok":300000,"output_per_mtok":1200000}}}"#,
    )
    .expect("write prices");
    let exec_block = if with_execution {
        r#"
execution:
  enabled: true
  allowed_profiles: [unit]
  profiles:
    unit:
      image: "alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc"
      executable: "/bin/true"
      args: []
      timeout_seconds: 30
      memory_mb: 256
      cpu_millis: 500
      pids: 32
"#
    } else {
        ""
    };
    let cfg = format!(
        r"schema_version: 1
mode: personal
models:
  price_catalog_file: prices.json
  providers:
    local_or:
      adapter: openrouter
      endpoint: http://127.0.0.1:{port}
      api_key_env: TEST_OR_KEY
      allowed_modes: [personal_local]
  profiles:
    local:
      provider: local_or
      model: fixture/test-model
      upstreams: [fixture]
      billing_kind: api_usage
      enforcement: api_hard
{exec_block}"
    );
    let path = dir.join("sych-test.yaml");
    fs::write(&path, cfg).expect("write sych-test.yaml");
    path
}

#[cfg(unix)]
pub fn install_fake_gh(dir: &Path, token: Option<&str>) -> (PathBuf, String) {
    let bin = dir.join("fake-gh-bin");
    fs::create_dir_all(&bin).expect("mkdir fake-gh-bin");
    let log = dir.join("gh-invocations.log");
    let body = match token {
        Some(tok) => format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\nif [ \"$1\" = \"auth\" ] && [ \"$2\" = \"token\" ]; then\n  printf '%s\\n' '{tok}'\n  exit 0\nfi\nexit 1\n",
            log.display()
        ),
        None => format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\nexit 1\n",
            log.display()
        ),
    };
    let gh_path = bin.join("gh");
    fs::write(&gh_path, body).expect("write fake gh");
    fs::set_permissions(&gh_path, fs::Permissions::from_mode(0o755)).expect("chmod fake gh");
    let orig_path = env::var("PATH").unwrap_or_default();
    (log, format!("{}:{orig_path}", bin.display()))
}

pub fn run_sych(
    cwd: &Path,
    data_home: &Path,
    args: &[&str],
    path_env: &str,
    log_level: &str,
    extra_env: &[(&str, Option<&str>)],
) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sych"));
    cmd.current_dir(cwd)
        .env("PATH", path_env)
        .env("XDG_CONFIG_HOME", data_home.join("xdg-config"))
        .env("XDG_DATA_HOME", data_home.join("xdg-data"))
        .env("APPDATA", data_home.join("xdg-config"))
        .env("LOCALAPPDATA", data_home.join("xdg-data"))
        .env("SYCH_LOG", log_level)
        .env("TEST_OR_KEY", "test-openrouter-key")
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_ENTERPRISE_TOKEN")
        .env_remove("GITHUB_ENTERPRISE_TOKEN")
        .env_remove("GH_HOST")
        .args(args);
    for (k, v) in extra_env {
        match v {
            Some(val) => {
                cmd.env(k, val);
            }
            None => {
                cmd.env_remove(k);
            }
        }
    }
    cmd.output().expect("execute sych")
}

pub fn collect_all_files(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_all_files(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

pub fn extract_html_report_view(html: &str) -> Value {
    let marker = r#"<script id="sych-report-data" type="application/json">"#;
    let after = html
        .split_once(marker)
        .map(|(_, rest)| rest)
        .expect("sych-report-data script tag in report.html");
    let payload = after
        .split_once("</script>")
        .map(|(json_str, _)| json_str)
        .expect("closing script tag in report.html");
    serde_json::from_str(payload).expect("valid ReportView JSON in report.html")
}

pub fn assert_no_secret_bytes(label: &str, haystack: &[u8], needles: &[&str]) {
    for needle in needles {
        assert!(
            !haystack
                .windows(needle.len())
                .any(|window| window == needle.as_bytes()),
            "secret `{needle}` leaked into {label}"
        );
    }
}
