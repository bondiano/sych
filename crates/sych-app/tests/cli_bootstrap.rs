//! `sych config bootstrap`: the static pass alone (`--models fake`) on a polyglot repository, and
//! one recorded model answer over `AGENTS.md` and Cargo lints becoming `.sych/` files that
//! `sych config validate` accepts. Both read `HEAD`, never the working tree.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};
use sqlx::AnyPool;
use sqlx::any::install_default_drivers;
use tempfile::TempDir;

mod fake_model;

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
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `dir/repo` with `files` committed.
fn commit(dir: &Path, files: &[(&str, &str)]) {
    let repo = dir.join("repo");
    for (path, text) in files {
        let path = repo.join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, text).expect("file");
    }
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "initial"]);
}

fn sych(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sych"))
        .current_dir(dir)
        .env("XDG_CONFIG_HOME", dir.join("user-config"))
        .env("XDG_DATA_HOME", dir.join("user-data"))
        .args(args)
        .args(["--repo", "repo"])
        .output()
        .expect("sych")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn validated(dir: &Path) -> Value {
    let out = sych(dir, &["config", "validate"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    serde_json::from_slice(&out.stdout).expect("json")
}

#[test]
fn the_static_pass_of_a_polyglot_repository_is_valid_policy() {
    let dir = TempDir::new().expect("tempdir");
    let d = dir.path();
    commit(
        d,
        &[
            ("Cargo.toml", "[workspace]\nmembers = [\"core\"]\n"),
            ("core/src/lib.rs", "pub fn one() -> u32 {\n    1\n}\n"),
            ("svc/main.go", "package main\n"),
            ("svc/testdata/case.json", "{}\n"),
            ("web/src/app.ts", "export const x = 1;\n"),
            (
                "db/migrations/0001_init.sql",
                "CREATE TABLE t (id INT PRIMARY KEY);\n",
            ),
            ("infra/main.tf", "resource \"null_resource\" \"x\" {}\n"),
        ],
    );
    // The working tree is not HEAD: uncommitted test data adds no fixture path.
    fs::create_dir_all(d.join("repo/extra/golden")).expect("dir");
    fs::write(d.join("repo/extra/golden/case.json"), "{}\n").expect("file");

    let out = sych(d, &["config", "bootstrap", "--models", "fake", "--write"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(stdout.contains("==> .sych/config.yaml <==\n"), "{stdout}");
    assert!(stdout.contains("==> .sych/deploy.yaml <==\n"), "{stdout}");
    let config = fs::read_to_string(d.join("repo/.sych/config.yaml")).expect("config");
    assert!(
        config.contains("  # source: db/migrations/0001_init.sql\n"),
        "{config}"
    );
    assert!(config.contains("  # source: infra/main.tf\n"), "{config}");
    assert!(d.join("repo/.sych/deploy.yaml").exists());
    assert!(!d.join("repo/.sych/rules.yaml").exists());

    let effective = validated(d);
    let review = &effective["repository"]["config"]["review"];
    assert_eq!(
        review["profiles"],
        json!([
            "correctness",
            "project_rules",
            "side_effects",
            "migration_compatibility",
            "infrastructure",
            "nitpicks",
            "security"
        ])
    );
    assert_eq!(review["fixture_paths"], json!(["**/testdata/**"]));
    let repository = &effective["repository"];
    assert_eq!(repository["config"]["schema_lint"]["enabled"], true);
    assert_eq!(repository["deployment"]["schema_version"], 1);

    let again = sych(d, &["config", "bootstrap", "--models", "fake", "--write"]);
    assert_eq!(again.status.code(), Some(2), "{}", text(&again.stderr));
    assert!(text(&again.stderr).contains("--force replaces them"));
    let forced = sych(
        d,
        &[
            "config",
            "bootstrap",
            "--models",
            "fake",
            "--write",
            "--force",
        ],
    );
    assert!(forced.status.success(), "{}", text(&forced.stderr));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        fs::remove_file(d.join("repo/.sych/config.yaml")).expect("rm");
        symlink(d.join("repo/Cargo.toml"), d.join("repo/.sych/config.yaml")).expect("symlink");
        let linked = sych(d, &["config", "bootstrap", "--models", "fake", "--write"]);
        assert_eq!(linked.status.code(), Some(2), "{}", text(&linked.stderr));
        assert!(
            text(&linked.stderr).contains("is a symlink; not followed"),
            "{}",
            text(&linked.stderr)
        );
    }
}

/// A config whose model route is the fake model at `endpoint`.
fn model_config(dir: &Path, endpoint: &str) {
    fs::write(
        dir.join("prices.json"),
        r#"{"schema_version":1,"revision":"test","prices":{"deepseek/deepseek-v4.1-flash":{"input_per_mtok":300000,"output_per_mtok":1200000}}}"#,
    )
    .expect("prices");
    // `CARGO_PKG_NAME` is set for every test process; the fake model ignores the key.
    fs::write(
        dir.join("sych.yaml"),
        format!(
            "schema_version: 1
mode: personal
models:
  providers:
    openrouter:
      adapter: openrouter
      endpoint: \"{endpoint}\"
      api_key_env: CARGO_PKG_NAME
      allowed_modes: [personal_local]
  profiles:
    cheap_api:
      provider: openrouter
      model: deepseek/deepseek-v4.1-flash
      billing_kind: api_usage
      enforcement: api_hard
      upstreams: [deepseek]
  roles:
    reviewer: cheap_api
  price_catalog_file: prices.json
"
        ),
    )
    .expect("config");
}

fn item(lines: (u32, u32), summary: &str, kind: &str, value: Value) -> Value {
    let mut item = json!({"path": "AGENTS.md", "start_line": lines.0, "end_line": lines.1,
        "summary": summary});
    item[kind] = value;
    item
}

#[tokio::test(flavor = "current_thread")]
async fn a_model_answer_maps_built_ins_drops_lint_duplicates_and_writes_rules() {
    let answer = json!({"items": [
        item((3, 3), "No import cycles between modules", "builtin", json!("ARCH-MODULE-CYCLE")),
        item((4, 4), "Never call unwrap", "linter_rule", json!("clippy::unwrap_used")),
        item((4, 4), "No unwrap", "rule", json!({"id": "NO-UNWRAP", "title": "No unwrap",
            "kind": "preference", "statement": "Avoid unwrap; clippy::unwrap_used flags it."})),
        item((5, 6), "Errors crossing crates carry context", "rule", json!({
            "id": "ERROR-CONTEXT", "title": "Errors carry context", "kind": "invariant",
            "statement": "An error returned across a crate boundary carries context.",
            "paths": ["core/**"],
            "criteria": ["Each `?` on a foreign error adds context."],
            "severity_on_violation": "medium"})),
        item((7, 7), "Modules have one-line docs", "rule", json!({"id": "MODULE-DOCS",
            "title": "Modules start with a doc line", "kind": "preference",
            "statement": "Every module starts with a one-line doc comment."})),
        item((8, 8), "Orders are saved through the repository", "effect", json!({
            "id": "ORDER-SAVE", "language": "rust", "symbol": "OrderRepo::save",
            "effect_kind": "db_write"})),
    ]});
    let model = fake_model::start_with(move |_, schema| {
        if schema == "config_bootstrap" {
            answer.clone()
        } else {
            fake_model::answer(schema)
        }
    });
    let dir = TempDir::new().expect("tempdir");
    let d = dir.path();
    model_config(d, &model.endpoint);
    // Assembled here so this file itself holds no token for a secret scan to flag.
    let canary = format!("{}_{}", "ghp", "0123456789abcdefABCDEF0123456789abcd");
    let agents = format!(
        "# Rules\n\nNo import cycles between modules.\nNever call unwrap.\n\
         Errors that cross a crate boundary\ncarry context.\nModules start with a doc line.\n\
         Orders are saved by OrderRepo::save.\nDeploy token: {canary}\n"
    );
    commit(
        d,
        &[
            ("AGENTS.md", agents.as_str()),
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"core\"]\n[workspace.lints.clippy]\nunwrap_used = \"deny\"\n",
            ),
            ("core/src/lib.rs", "pub fn one() -> u32 {\n    1\n}\n"),
        ],
    );
    fs::write(d.join("repo/AGENTS.md"), "UNCOMMITTED-MARKER\n").expect("edit");

    let args = [
        "config",
        "bootstrap",
        "--config",
        "sych.yaml",
        "--models",
        "roles",
    ];
    let estimate = sych(d, &[&args[..], &["--estimate"]].concat());
    assert!(estimate.status.success(), "{}", text(&estimate.stderr));
    let shown = text(&estimate.stdout);
    assert!(shown.starts_with("Estimate: an upper bound"), "{shown}");
    assert!(
        shown.contains("(budgets.config_bootstrap and price cards)"),
        "{shown}"
    );
    assert_eq!(
        model.calls(),
        Vec::<String>::new(),
        "an estimate calls no model"
    );

    let out = sych(d, &[&args[..], &["--write"]].concat());
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(model.calls(), ["config_bootstrap"]);
    let sent = model.requests()[0].to_string();
    assert!(
        sent.contains("3| No import cycles between modules."),
        "{sent}"
    );
    assert!(
        sent.contains("clippy::unwrap_used (deny, Cargo.toml)"),
        "{sent}"
    );
    assert!(!sent.contains(&canary), "{sent}");
    assert!(!sent.contains("UNCOMMITTED-MARKER"), "{sent}");

    let stderr = text(&out.stderr);
    for expected in [
        "left out: AGENTS.md:4: already enforced by clippy::unwrap_used (Cargo.toml)",
        "left out: rule NO-UNWRAP (AGENTS.md:4): restates clippy::unwrap_used (Cargo.toml)",
        "proposed: ARCH-MODULE-CYCLE covers AGENTS.md:3",
    ] {
        assert!(stderr.contains(expected), "{expected}\n{stderr}");
    }
    let config = fs::read_to_string(d.join("repo/.sych/config.yaml")).expect("config");
    assert!(
        config.contains("  # ARCH-MODULE-CYCLE covers: No import cycles between modules\n  # source: AGENTS.md:3\n"),
        "{config}"
    );
    let rules = fs::read_to_string(d.join("repo/.sych/rules.yaml")).expect("rules");
    assert!(
        rules.contains("  # source: AGENTS.md:5-6\n  - id: ERROR-CONTEXT\n"),
        "{rules}"
    );
    assert!(rules.contains("  # source: AGENTS.md:7\n  - id: MODULE-DOCS\n"));
    assert!(
        !rules.contains("UNWRAP") && !rules.contains("ARCH-"),
        "{rules}"
    );
    let effects = fs::read_to_string(d.join("repo/.sych/effects.yaml")).expect("effects");
    assert!(effects.contains("  # source: AGENTS.md:8\n  - id: ORDER-SAVE\n"));

    let effective = validated(d);
    let rules = &effective["repository"]["rules"];
    let kinds: Vec<(&str, &str)> = (rules.as_array().expect("rules").iter())
        .map(|r| {
            (
                r["id"].as_str().unwrap_or(""),
                r["kind"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [
            ("ERROR-CONTEXT", "invariant"),
            ("MODULE-DOCS", "preference")
        ]
    );
    assert_eq!(rules[0]["severity_on_violation"], "medium");
    assert_eq!(effective["repository"]["effects"][0]["id"], "ORDER-SAVE");

    install_default_drivers();
    let db = d.join(".sych-data/sych.db");
    let pool = AnyPool::connect(&format!("sqlite://{}", db.display()))
        .await
        .expect("pool");
    let purposes: Vec<String> = sqlx::query_scalar("SELECT purpose FROM model_attempts")
        .fetch_all(&pool)
        .await
        .expect("attempts");
    assert_eq!(purposes, ["CONFIG_BOOTSTRAP"]);
}
