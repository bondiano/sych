//! Linter selection, PostgreSQL migration and API spec detection, config isolation, and JSON
//! parsers.

use std::env;
use std::process::Command;

use super::*;
use crate::git::SnapshotRequest;

fn snapshot(base: &[(&str, &str)], head: &[(&str, &str)]) -> (tempfile::TempDir, LocalSnapshot) {
    let repo = tempfile::tempdir().expect("repo");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(repo.path())
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap_or_default())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .args(args)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    for (files, msg) in [(base, "base"), (head, "head")] {
        for (path, text) in files {
            let full = repo.path().join(path);
            fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
            fs::write(full, text).expect("write");
        }
        git(&["add", "-A"]);
        git(&["commit", "-q", "--allow-empty", "-m", msg]);
    }
    let snap = LocalSnapshot::capture(&SnapshotRequest {
        repo: repo.path(),
        base: "HEAD~1",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snapshot");
    (repo, snap)
}

#[test]
fn each_linter_selects_its_files() {
    let head = [
        ("app/a.py", "x = 1\n"),
        ("web/a.js", "let a = 1;\n"),
        ("web/a.tsx", "export const A = () => null;\n"),
        ("db/q.sql", "SELECT 1;\n"),
        (
            "migrations/001_users.sql",
            "CREATE TABLE users (id BIGINT PRIMARY KEY);\n",
        ),
        (
            "migrations/postgres/002_idx.sql",
            "CREATE INDEX idx_users ON users (id);\n",
        ),
        (
            "migrations/sqlite/001_users.sql",
            "CREATE TABLE users (id INTEGER PRIMARY KEY);\n",
        ),
        (
            "migrations/003_local.sql",
            "PRAGMA foreign_keys = ON;\nCREATE TABLE t (id INTEGER PRIMARY KEY AUTOINCREMENT);\n",
        ),
        (
            "migrations/mysql/001_users.sql",
            "CREATE TABLE users (id BIGINT AUTO_INCREMENT PRIMARY KEY) ENGINE=InnoDB;\n",
        ),
        (
            "api/openapi.yaml",
            "openapi: 3.1.0\ninfo:\n  title: API\n  version: 1.0.0\npaths: {}\n",
        ),
        (
            "api/swagger.json",
            "{\"swagger\":\"2.0\",\"info\":{\"title\":\"Legacy\",\"version\":\"1.0\"},\"paths\":{}}\n",
        ),
        (
            "events/asyncapi.yaml",
            "asyncapi: 3.0.0\ninfo:\n  title: Events\n  version: 1.0.0\nchannels: {}\n",
        ),
        (
            "events/asyncapi2.yaml",
            "asyncapi: 2.6.0\ninfo:\n  title: Legacy Events\n  version: 1.0.0\nchannels: {}\n",
        ),
        (
            "package.json",
            "{\"name\":\"app\",\"version\":\"1.0.0\",\"description\":\"openapi client\"}\n",
        ),
        (
            "schemas/model.schema.json",
            "{\"$schema\":\"https://json-schema.org/draft/2020-12/schema\",\"type\":\"object\"}\n",
        ),
        ("src/Order.php", "<?php\n$a = 1;\n"),
        ("R/orders.R", "x <- 1\n"),
        ("R/orders.r", "x <- 1\n"),
        ("src/shop/orders.cljc", "(ns shop.orders)\n"),
        (".github/workflows/ci.yml", "on: push\njobs: {}\n"),
        ("tools/setup/action.yaml", "name: Setup\nruns: {}\n"),
        ("README.md", "# Doc\n"),
        ("config.yml", "feature: true\n"),
    ];
    let (_repo, snap) = snapshot(&[("README.md", "init\n")], &head);
    let picks = |path: &str| -> Vec<&str> {
        LINTERS
            .iter()
            .filter(|l| (l.selects)(&snap, path))
            .map(|l| l.tool)
            .collect()
    };
    assert_eq!(picks("app/a.py"), ["ruff"]);
    assert_eq!(picks("web/a.js"), ["oxlint"]);
    assert_eq!(picks("web/a.tsx"), ["oxlint"]);
    assert_eq!(picks("db/q.sql"), ["sqruff"]);
    assert_eq!(picks("migrations/001_users.sql"), ["sqruff", "squawk"]);
    assert_eq!(
        picks("migrations/postgres/002_idx.sql"),
        ["sqruff", "squawk"]
    );
    assert_eq!(picks("migrations/sqlite/001_users.sql"), ["sqruff"]);
    assert_eq!(picks("migrations/003_local.sql"), ["sqruff"]);
    assert_eq!(picks("migrations/mysql/001_users.sql"), ["sqruff"]);
    assert_eq!(picks("api/openapi.yaml"), ["vacuum"]);
    assert_eq!(picks("api/swagger.json"), ["vacuum"]);
    assert_eq!(picks("events/asyncapi.yaml"), ["vacuum"]);
    assert_eq!(picks("events/asyncapi2.yaml"), [] as [&str; 0]);
    assert_eq!(picks("package.json"), [] as [&str; 0]);
    assert_eq!(picks("schemas/model.schema.json"), [] as [&str; 0]);
    assert_eq!(picks("src/Order.php"), ["mago"]);
    assert_eq!(picks("R/orders.R"), ["jarl"]);
    assert_eq!(picks("R/orders.r"), ["jarl"]);
    assert_eq!(picks("src/shop/orders.cljc"), ["clj-kondo"]);
    assert_eq!(picks(".github/workflows/ci.yml"), ["actionlint", "zizmor"]);
    assert_eq!(picks("tools/setup/action.yaml"), ["zizmor"]);
    assert!(picks("README.md").is_empty() && picks("config.yml").is_empty());
}

#[test]
fn js_plugins_or_js_configs_disable_the_project_oxlint_config() {
    let root = tempfile::tempdir().expect("tempdir");
    fs::write(root.path().join(".oxlintrc.json"), r#"{"rules": {}}"#).expect("write");
    assert!(!run::oxlint_runs_code(root.path()));
    fs::create_dir_all(root.path().join("pkg")).expect("dir");
    fs::write(
        root.path().join("pkg/.oxlintrc.json"),
        r#"{"jsPlugins": ["./plugin.js"]}"#,
    )
    .expect("write");
    assert!(run::oxlint_runs_code(root.path()));
    let ts = tempfile::tempdir().expect("tempdir");
    fs::write(ts.path().join("oxlint.config.ts"), "export default {}").expect("write");
    assert!(run::oxlint_runs_code(ts.path()));
}

#[test]
fn vacuum_config_tracks_local_ruleset_and_isolates_custom_functions_or_urls() {
    let safe = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(safe.path().join("rules")).expect("mkdir");
    fs::write(
        safe.path().join("rules/api.yaml"),
        "extends: [[spectral:oas, recommended]]\n",
    )
    .expect("write ruleset");
    fs::write(
        safe.path().join("vacuum.conf.yaml"),
        "ruleset: ./rules/api.yaml\n",
    )
    .expect("write conf");
    let (configs, isolate_safe) = specs::inspect_vacuum_config(safe.path());
    assert!(!isolate_safe);
    assert_eq!(configs, ["rules/api.yaml", "vacuum.conf.yaml"]);

    let custom_fn = tempfile::tempdir().expect("tempdir");
    fs::write(
        custom_fn.path().join("vacuum.conf.yaml"),
        "functions: ./custom\n",
    )
    .expect("write");
    assert!(specs::inspect_vacuum_config(custom_fn.path()).1);

    let remote_rs = tempfile::tempdir().expect("tempdir");
    fs::write(
        remote_rs.path().join("vacuum.conf.yaml"),
        "ruleset: https://example.invalid/ruleset.yaml\n",
    )
    .expect("write");
    assert!(specs::inspect_vacuum_config(remote_rs.path()).1);
}

#[test]
fn actionlint_json_becomes_diagnostics() {
    let text = r#"[{"message":"property \"missing\" is not defined","filepath":".github/workflows/ci.yml","line":10,"column":17,"kind":"expression"}]"#;
    let (found, _) = run::actionlint(text).expect("parses");
    assert_eq!(found[0].path, ".github/workflows/ci.yml");
    assert_eq!(found[0].line, 10);
    assert_eq!(found[0].code.as_deref(), Some("actionlint::expression"));
    assert!(
        run::actionlint("").expect("no findings").0.is_empty(),
        "{:?}",
        run::actionlint("").expect("no findings").0
    );
    assert!(run::actionlint("not json").is_err());
}

#[test]
fn squawk_json_maps_zero_based_lines_and_rejects_empty_or_failed_exits() {
    let text = r#"[{"file":"migrations/001.sql","line":0,"column":0,"level":"Warning","message":"during normal index creation, table updates are blocked","note":null,"help":"use `concurrently`","rule_name":"require-concurrent-index-creation"}]"#;
    let (found, limitations) = run::squawk(text, Some(1)).expect("parses");
    assert_eq!(limitations, [] as [String; 0]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].path, "migrations/001.sql");
    assert_eq!(found[0].line, 1);
    assert_eq!(found[0].level, "warning");
    assert_eq!(
        found[0].code.as_deref(),
        Some("require-concurrent-index-creation")
    );
    assert!(found[0].message.contains("help: use `concurrently`"));

    assert_eq!(
        run::squawk("[]", Some(0)).expect("clean").0,
        [] as [sych_core::CiDiagnostic; 0]
    );
    assert!(
        run::squawk("", Some(1)).is_err(),
        "empty stdout on config failure must fail rather than pass silently"
    );
    assert!(run::squawk("[]", Some(2)).is_err());
}
