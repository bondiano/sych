//! Linter selection, PostgreSQL migration and API spec detection, config isolation, and the
//! squawk parser.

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
    assert_eq!(picks(".github/workflows/ci.yml"), ["jactionlint", "zizmor"]);
    assert_eq!(picks("tools/setup/action.yaml"), ["jactionlint", "zizmor"]);
    assert!(picks("README.md").is_empty() && picks("config.yml").is_empty());
}

#[test]
fn infrastructure_and_agent_linters_select_their_files() {
    let head = [
        (".github/dependabot.yml", "version: 2\nupdates: []\n"),
        ("Dockerfile", "FROM alpine\n"),
        ("deploy/api.Dockerfile", "FROM alpine\n"),
        ("Dockerfile.dockerignore", "target\n"),
        ("scripts/build.sh", "echo hi\n"),
        ("scripts/release", "#!/usr/bin/env -S bash -eu\necho hi\n"),
        ("scripts/notes", "release notes\n"),
        ("scripts/tool.py", "#!/bin/sh\n"),
        (
            "deploy/app.yaml",
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: web\n",
        ),
        (
            "chart/templates/svc.yaml",
            "apiVersion: v1\nkind: Service\nmetadata:\n  name: {{ .Release.Name }}\n",
        ),
        ("AGENTS.md", "# Agents\n"),
        ("pkg/CLAUDE.md", "# Pkg\n"),
        (".claude/skills/deploy/SKILL.md", "---\nname: deploy\n---\n"),
        (".claude-plugin/plugin.json", "{}\n"),
        (".github/prompts/review.prompt.md", "Review.\n"),
    ];
    let (_repo, snap) = snapshot(&[("README.md", "init\n")], &head);
    let picks = |path: &str| -> Vec<&str> {
        LINTERS
            .iter()
            .filter(|l| (l.selects)(&snap, path))
            .map(|l| l.tool)
            .collect()
    };
    assert_eq!(picks(".github/dependabot.yml"), ["jactionlint", "zizmor"]);
    assert_eq!(picks("Dockerfile"), ["hadolint"]);
    assert_eq!(picks("deploy/api.Dockerfile"), ["hadolint"]);
    assert_eq!(picks("scripts/build.sh"), ["shellcheck"]);
    assert_eq!(picks("scripts/release"), ["shellcheck"]);
    assert_eq!(picks("scripts/tool.py"), ["ruff"]);
    assert_eq!(picks("deploy/app.yaml"), ["kubeconform"]);
    for agent in [
        "AGENTS.md",
        "pkg/CLAUDE.md",
        ".claude/skills/deploy/SKILL.md",
        ".claude-plugin/plugin.json",
        ".github/prompts/review.prompt.md",
    ] {
        assert_eq!(picks(agent), ["agnix"], "{agent}");
    }
    for nothing in [
        "Dockerfile.dockerignore",
        "scripts/notes",
        "chart/templates/svc.yaml",
    ] {
        assert_eq!(picks(nothing), [] as [&str; 0], "{nothing}");
    }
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
fn vacuum_config_tracks_viper_variants_and_nested_extends_while_isolating_bypasses() {
    let safe = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(safe.path().join("rules/sub")).expect("mkdir");
    fs::write(
        safe.path().join("rules/shared.yaml"),
        "extends: [[spectral:oas, recommended]]\n",
    )
    .expect("write shared");
    fs::write(
        safe.path().join("rules/sub/nested.yaml"),
        "extends: ../shared.yaml\n",
    )
    .expect("write nested");
    fs::write(
        safe.path().join("rules/api.yaml"),
        "extends:\n  - ./sub/nested.yaml\n  - [vacuum:oas, recommended]\n",
    )
    .expect("write ruleset");
    fs::write(safe.path().join(".vacuumignore"), "").expect("write ignore");
    fs::write(safe.path().join("rules/extra.ignore"), "").expect("write extra ignore");
    fs::write(
        safe.path().join("vacuum.conf.yml"),
        "lint:\n  ruleset: ./rules/api.yaml\n  ignore-file:\n    - ./.vacuumignore\n    - ./rules/extra.ignore\n  allow-http: false\n  openlint: false\n",
    )
    .expect("write conf");
    let (configs, isolate_safe) = specs::inspect_vacuum_config(safe.path()).expect("safe config");
    assert!(!isolate_safe);
    assert_eq!(
        configs,
        [
            ".vacuumignore",
            "rules/api.yaml",
            "rules/extra.ignore",
            "rules/shared.yaml",
            "rules/sub/nested.yaml",
            "vacuum.conf.yml",
        ]
    );

    let bare = tempfile::tempdir().expect("tempdir");
    fs::write(bare.path().join("vacuum.conf"), "allow-http: false\n").expect("write bare");
    assert_eq!(
        specs::inspect_vacuum_config(bare.path()).expect("bare"),
        (vec!["vacuum.conf".to_owned()], false)
    );

    for (cfg_name, body) in [
        ("vacuum.conf", "functions: ./custom\n"),
        ("vacuum.conf.yaml", "1: 2\nfunctions: ./custom\n"),
        ("vacuum.conf.yaml", "functions: ./custom\nallow-http: yes\n"),
        (
            "vacuum.conf.yaml",
            "functions: ./custom\nallow-http: \"true\"\n",
        ),
        (
            "vacuum.conf.yaml",
            "functions: ./custom\nruleset: [./rules/api.yaml]\n",
        ),
        ("vacuum.conf.yaml", "lint:\n  functions: ./custom\n"),
        ("vacuum.conf.yaml", "lint:\n  output: /tmp/out.sarif\n"),
        (
            "vacuum.conf.yaml",
            "lint:\n  fix: true\n  fix-file: ./out.yaml\n",
        ),
        (
            "vacuum.conf.yaml",
            "lint:\n  globbed-files: \"../*.yaml\"\n",
        ),
        ("vacuum.conf.yaml", "lint:\n  openlint: true\n"),
        ("vacuum.conf.yaml", "lint: not-an-object\n"),
        (
            "vacuum.conf.yaml",
            "lint:\n  ignore-file:\n    - ~/outside\n",
        ),
        ("vacuum.conf.yaml", "lint:\n  ruleset: $HOME/ruleset.yaml\n"),
        ("vacuum.conf.yaml", "ruleset: ./ruleset.js\n"),
        ("vacuum.conf.json", "functions: ./custom\n"),
        ("vacuum.conf.json", r#"{"lint.functions": "./custom"}"#),
        ("vacuum.conf.json", r#"{"allow-private-networks": "true"}"#),
        ("vacuum.conf.toml", "functions: ./custom\n"),
        ("vacuum.conf.toml", "ignore-file = \"../outside\"\n"),
        ("vacuum.conf.ini", "functions=./custom\n"),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("ruleset.js"), "export default {};\n").expect("write js");
        fs::write(dir.path().join(cfg_name), body).expect("write");
        assert!(
            specs::inspect_vacuum_config(dir.path()).expect("parsed").1,
            "must isolate {cfg_name} with {body:?}"
        );
    }

    for nested_body in [
        "functionsDir: ./custom-js\n",
        "extends: https://example.invalid/ruleset.yaml\n",
        "extends:\n  - [../../outside.yaml, all]\n",
        "extends: ./custom.mjs\n",
        "overrides:\n  - files:\n      - \"*.yaml\"\n    extends: ./custom.cjs\n",
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("rules")).expect("mkdir");
        fs::write(dir.path().join("rules/custom.mjs"), "export default {};\n").expect("write mjs");
        fs::write(
            dir.path().join("rules/custom.cjs"),
            "module.exports = {};\n",
        )
        .expect("write cjs");
        fs::write(dir.path().join("rules/nested.yaml"), nested_body).expect("write nested");
        fs::write(
            dir.path().join("rules/api.yaml"),
            "extends: ./nested.yaml\n",
        )
        .expect("write api");
        fs::write(
            dir.path().join("vacuum.conf.yaml"),
            "ruleset: ./rules/api.yaml\n",
        )
        .expect("write conf");
        assert!(
            specs::inspect_vacuum_config(dir.path()).expect("parsed").1,
            "must isolate nested ruleset {nested_body:?}"
        );
    }

    for bad_yaml in [
        "ruleset: [unclosed\n",
        "[1, 2]: 3\nfunctions: ./evil.js\n",
        &format!("functions: ./evil.js\n{}", "---\na: 1\n".repeat(65)),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("vacuum.conf.yaml"), bad_yaml).expect("write broken");
        assert!(
            specs::inspect_vacuum_config(dir.path()).is_err(),
            "syntax or parser-differential YAML must fail closed with Err: {bad_yaml:?}"
        );
    }
}

#[test]
fn oasdiff_config_isolates_mixed_types_and_fails_closed_on_parse_errors() {
    let safe = tempfile::tempdir().expect("tempdir");
    fs::write(safe.path().join("err.txt"), "").expect("write err.txt");
    fs::write(
        safe.path().join("oasdiff.yaml"),
        "err-ignore: ./err.txt\nexclude-extensions:\n  - x-internal\n",
    )
    .expect("write safe");
    let (found, unsafe_cfg) = oasdiff::inspect_config(safe.path()).expect("safe");
    assert!(!unsafe_cfg);
    assert_eq!(found, ["err.txt", "oasdiff.yaml"]);

    for (name, body) in [
        (".oasdiff.yaml", "1: 2\nerr-ignore: /etc/hosts\n"),
        (".oasdiff.yaml", "template: 123\nerr-ignore: /etc/hosts\n"),
        ("oasdiff.yaml", "err-ignore: ~/outside\n"),
        ("oasdiff.yml", "warn-ignore: $HOME/outside\n"),
        (".oasdiff.yml", "warn-ignore: ../../outside\n"),
        (".oasdiff.json", r#"{"severity-levels": ["not-a-string"]}"#),
        (".oasdiff.toml", "template = 42\n"),
        (".oasdiff.hcl", "err-ignore = \"/etc/hosts\"\n"),
        ("oasdiff.env", "ERR_IGNORE=/etc/hosts\n"),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join(name), body).expect("write");
        assert!(
            oasdiff::inspect_config(dir.path()).expect("parsed").1,
            "must isolate {name} with {body:?}"
        );
    }

    for bad_cfg in [
        "err-ignore: [broken\n",
        "[1, 2]: 3\nerr-ignore: /etc/hosts\n",
        &format!("err-ignore: /etc/hosts\n{}", "---\na: 1\n".repeat(65)),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join(".oasdiff.yaml"), bad_cfg).expect("write");
        assert!(
            oasdiff::inspect_config(dir.path()).is_err(),
            "syntax or parser-differential YAML must fail closed with Err: {bad_cfg:?}"
        );
    }
}

#[test]
fn degraded_or_emptied_specs_fall_back_to_diff_base_classification() {
    let base = [
        (
            "api/empty.yaml",
            "openapi: 3.0.3\ninfo:\n  title: API\n  version: 1.0.0\npaths: {}\n",
        ),
        (
            "api/stripped.yaml",
            "openapi: 3.0.3\ninfo:\n  title: API\n  version: 1.0.0\npaths: {}\n",
        ),
        (
            "api/typo.yaml",
            "openapi: 3.0.3\ninfo:\n  title: API\n  version: 1.0.0\npaths: {}\n",
        ),
        (
            "events/emptied.yaml",
            "asyncapi: 3.0.0\ninfo:\n  title: Events\n  version: 1.0.0\nchannels: {}\n",
        ),
        ("config/app.yaml", "feature: true\n"),
    ];
    let head = [
        ("api/empty.yaml", "{}\n"),
        ("api/stripped.yaml", "openapi: 3.0.3\n"),
        (
            "api/typo.yaml",
            "open_api: 3.0.3\ninfo:\n  title: API\n  version: 1.0.0\npaths: {}\n",
        ),
        ("events/emptied.yaml", ""),
        ("config/app.yaml", "{}\n"),
    ];
    let (_repo, snap) = snapshot(&base, &head);
    for path in ["api/empty.yaml", "api/stripped.yaml", "api/typo.yaml"] {
        assert_eq!(
            specs::spec_kind(&snap, path),
            Some(specs::SpecKind::OpenApi)
        );
    }
    assert_eq!(
        specs::spec_kind(&snap, "events/emptied.yaml"),
        Some(specs::SpecKind::AsyncApi3)
    );
    assert_eq!(specs::spec_kind(&snap, "config/app.yaml"), None);

    let pair_paths: Vec<String> = oasdiff::pairs(&snap)
        .into_iter()
        .map(|(_, new)| new.as_str().to_owned())
        .collect();
    assert_eq!(
        pair_paths,
        ["api/empty.yaml", "api/stripped.yaml", "api/typo.yaml"]
    );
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
    assert_eq!(
        run::squawk("", Some(0)).expect("all excluded").0,
        [] as [sych_core::CiDiagnostic; 0]
    );
    assert!(
        run::squawk("", Some(1)).is_err(),
        "empty stdout on config failure must fail rather than pass silently"
    );
    assert!(run::squawk("[]", Some(2)).is_err());
}
