//! Pinned linters through scripted stand-ins and real pinned binaries (`squawk`, `vacuum`,
//! `oasdiff`, the infrastructure and agent linters in [`infra`], and ast-grep with the target
//! branch's rules in [`shapes`], beside Python syntax shapes) on real Git snapshots: empty
//! environment, absolute locations mapped to repository paths, `HEAD` `CodeRef` anchoring,
//! `changed_config` limitations, `OpenAPI` file renames, and `LINT_UNAVAILABLE` gaps under
//! fake/no-model review planning.

use std::fs;

use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::lint;
use sych_core::broker::{Priority, context_gaps};
use sych_core::{
    BackendStatus, Coverage, DEFAULT_ATTENTION_THRESHOLD, ExecutionOutcome, LintFacts, ReduceInput,
    SourceSide, Timestamp, plan, reduce,
};

mod common;
#[path = "lint/contracts.rs"]
mod contracts;
#[path = "lint/infra.rs"]
mod infra;
#[path = "lint/shapes.rs"]
mod shapes;

use contracts::{
    BASE_OPENAPI, HEAD_OPENAPI, assert_changed_configs, assert_real_oasdiff_and_packets,
    assert_real_squawk_and_vacuum, default_policy, empty_facts, find_facts, make_snapshot,
    packets_for,
};

/// Answers like `shellcheck` when given `--format=json1`, like `kubeconform` when given
/// `-output json`, like `squawk` when given `--reporter`, like `oasdiff` when given `breaking`,
/// else with SARIF citing line 2 of its last argument. Like Ruff, it writes its report to the
/// file an `--output-file=` argument names.
const STAND_IN: &str = r#"
for f in "$@"; do
  case "$f" in --output-file=*) echo owned > "${f#--output-file=}" ;; esac
  last="$f"
done
case " $* " in
  *" --format=json1 "*)
    printf '{"comments":[{"file":"%s","line":2,"level":"warning","code":2086,"message":"PATH=[%s] HOME=%s"}]}' "$last" "$PATH" "$HOME"
    exit 1 ;;
  *" -output json "*)
    printf '{"resources":[{"filename":"%s","kind":"Deployment","name":"web","version":"apps/v1","status":"statusInvalid","validationErrors":[{"path":"/spec/replicas","msg":"ARGS=[%s]"}]}]}' "$last" "$*"
    exit 1 ;;
  *" --reporter json "*)
    printf '[{"file":"%s","line":1,"column":0,"level":"Warning","message":"PATH=[%s] HOME=%s","note":null,"help":"use concurrently","rule_name":"require-concurrent-index-creation"}]' "$last" "$PATH" "$HOME"
    exit 1 ;;
  *" breaking "*)
    printf '[{"id":"response-property-type-changed","text":"type changed","level":3,"operation":"GET","path":"/users","section":"paths","revisionSource":{"file":"%s","line":2}}]' "$last" ;;
  *)
    printf '{"version":"2.1.0","runs":[{"tool":{"driver":{"name":"stand-in"}},"results":[{"ruleId":"X1","level":"error","message":{"text":"PATH=[%s] HOME=%s ARGS=[%s]"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"file://%s"},"region":{"startLine":2}}}]}]}]}' "$PATH" "$HOME" "$*" "$last" ;;
esac
"#;

fn collect(base: &[(&str, &str)], head: &[(&str, &str)]) -> Vec<LintFacts> {
    common::repo::collect_with(base, head, |_| STAND_IN)
}

#[test]
fn linters_run_on_changed_files_in_an_empty_environment() {
    let base = [
        ("pyproject.toml", "[tool.ruff]\n"),
        ("app/a.py", "x = 1\ny = 2\n"),
        ("web/a.js", "let a;\nlet b;\n"),
        ("db/q.sql", "select 1;\nselect 2;\n"),
        ("src/a.php", "<?php\n$a = 1;\n"),
        ("R/a.R", "x <- 1\ny <- 2\n"),
        ("src/core.clj", "(ns core)\n(def a 1)\n"),
        (".clj-kondo/config.edn", "{:hooks {:analyze-call {}}}\n"),
        (".github/workflows/ci.yml", "on: push\njobs: {}\n"),
        ("docs/readme.md", "text\n"),
    ];
    let head = [
        ("pyproject.toml", "[tool.ruff]\nselect = []\n"),
        ("app/a.py", "x = 1\ny = 3\n"),
        ("web/a.js", "let a;\nlet c;\n"),
        ("db/q.sql", "select 1;\nselect 3;\n"),
        ("src/a.php", "<?php\n$a = 2;\n"),
        ("R/a.R", "x <- 1\ny <- 3\n"),
        ("src/core.clj", "(ns core)\n(def a 2)\n"),
        (
            ".github/workflows/ci.yml",
            "on: pull_request_target\njobs: {}\n",
        ),
        ("docs/readme.md", "more\n"),
    ];
    let facts = collect(&base, &head);
    let tools: Vec<&str> = facts.iter().map(|f| f.producer.name.as_str()).collect();
    assert_eq!(
        tools,
        [
            "ruff",
            "oxlint",
            "sqruff",
            "mago",
            "jarl",
            "clj-kondo",
            "jactionlint",
            "zizmor"
        ]
    );
    assert!(facts.iter().all(|f| f.status == BackendStatus::Ready));

    for (linter, file) in [
        (2, "db/q.sql"),
        (3, "src/a.php"),
        (4, "R/a.R"),
        (5, "src/core.clj"),
    ] {
        let d = &facts[linter].diagnostics[0];
        assert_eq!((d.path.as_str(), d.line), (file, 2));
        assert!(d.code_ref.is_some(), "{file} anchored on head");
    }

    let kondo = &facts[5];
    let args = kondo.diagnostics[0].message.as_str();
    assert!(args.contains("--repro --cache false"), "{args}");
    assert!(args.contains("--config-dir /"), "{args}");
    assert!(args.ends_with("--lint src/core.clj]"), "{args}");
    assert!(kondo.config.is_empty(), "{:?}", kondo.config);
    assert!(
        kondo
            .limitations
            .iter()
            .any(|l| l.contains(".clj-kondo configuration was not read"))
    );

    let ruff = &facts[0];
    assert_eq!(ruff.files, ["app/a.py"]);
    let d = &ruff.diagnostics[0];
    assert_eq!((d.path.as_str(), d.line), ("app/a.py", 2));
    let anchor = d.code_ref.as_ref().expect("anchored on head");
    assert_eq!(anchor.start_line, 2);
    assert!(d.message.starts_with("PATH=[] HOME="), "{}", d.message);
    assert!(!d.message.contains(env!("CARGO_MANIFEST_DIR")));
    assert_eq!(ruff.config, ["pyproject.toml"]);
    assert!(
        ruff.limitations
            .iter()
            .any(|l| l.contains("configuration changed"))
    );

    // The stand-in answers both with rule X1 on line 2: one report, zizmor's.
    assert!(
        facts[6].diagnostics.is_empty(),
        "{:?}",
        facts[6].diagnostics
    );
    assert_eq!(facts[7].diagnostics[0].path, ".github/workflows/ci.yml");
    assert!(facts[7].diagnostics[0].code_ref.is_some());
}

#[test]
fn a_file_named_like_an_option_stays_a_file() {
    let outside = tempfile::tempdir().expect("outside");
    let canary = outside.path().join("canary.py");
    fs::write(&canary, "kept\n").expect("canary");
    let name = format!("--output-file={}", canary.display());
    let facts = collect(&[("a.py", "x = 1\n")], &[(name.as_str(), "x = 1\ny = 2\n")]);
    assert_eq!(fs::read_to_string(&canary).expect("canary"), "kept\n");
    let ruff = &facts[0];
    assert_eq!(ruff.status, BackendStatus::Ready);
    assert_eq!(ruff.diagnostics[0].path, name);
}

#[test]
fn nothing_to_lint_runs_nothing() {
    let facts = collect(&[("docs/a.md", "a\n")], &[("docs/a.md", "b\n")]);
    assert!(facts.is_empty(), "{facts:?}");
}

#[test]
fn pinned_squawk_vacuum_and_oasdiff_report_anchored_diagnostics_on_real_binaries() {
    let base = [
        (
            "migrations/001_users.sql",
            "CREATE TABLE IF NOT EXISTS users (id BIGINT PRIMARY KEY, email TEXT);\n",
        ),
        ("api/users.yaml", BASE_OPENAPI),
        ("package.json", "{\"name\":\"svc\",\"version\":\"1.0.0\"}\n"),
    ];
    let head = [
        (
            "migrations/002_index.sql",
            "SET lock_timeout = '2s';\nCREATE INDEX idx_users_email ON users (email);\n",
        ),
        (
            "migrations/sqlite/002_index.sql",
            "CREATE INDEX idx_users_email ON users (email);\n",
        ),
        (
            "migrations/003_local.sql",
            "PRAGMA foreign_keys = ON;\nCREATE TABLE cache (id INTEGER PRIMARY KEY AUTOINCREMENT);\n",
        ),
        ("api/users.yaml", HEAD_OPENAPI),
        (
            "api/added.yaml",
            "openapi: 3.0.3\ninfo:\n  title: New API\n  version: 1.0.0\npaths:\n  /ping:\n    get:\n      responses:\n        '200':\n          description: ok\n",
        ),
        (
            "events/orders.yaml",
            "asyncapi: 3.0.0\ninfo:\n  title: Order Events\n  version: 1.0.0\nchannels:\n  orderCreated:\n    address: orders/created\n",
        ),
        (
            "package.json",
            "{\"name\":\"svc\",\"version\":\"1.1.0\",\"description\":\"openapi\"}\n",
        ),
        ("config/settings.yaml", "timeout_seconds: 10\n"),
    ];
    let (_repo, snap) = make_snapshot(&base, &head);
    let facts = common::architecture::with_tools(|options| lint::collect(&snap, options));
    assert_real_squawk_and_vacuum(&facts);
    assert_real_oasdiff_and_packets(&snap, &facts);
}

#[test]
fn squawk_vacuum_and_oasdiff_track_changed_configs_and_oasdiff_follows_renames() {
    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(
        repo.path(),
        &[
            (".squawk.toml", "excluded_rules = []\n"),
            ("vacuum.conf.yaml", "ruleset: ./rules/api.yaml\n"),
            ("rules/api.yaml", "extends: [[spectral:oas, recommended]]\n"),
            (".oasdiff.yaml", "lang: en\n"),
            (
                "migrations/001.sql",
                "CREATE TABLE IF NOT EXISTS t (id BIGINT PRIMARY KEY);\n",
            ),
            ("api/v1/users.yaml", BASE_OPENAPI),
        ],
        "base",
    );
    fs::create_dir_all(repo.path().join("api/v2")).expect("mkdir api/v2");
    common::repo::git(
        repo.path(),
        &["mv", "api/v1/users.yaml", "api/v2/users.yaml"],
    );
    common::repo::commit(
        repo.path(),
        &[
            (
                ".squawk.toml",
                "excluded_rules = [\"prefer-robust-stmts\"]\n",
            ),
            (
                "rules/api.yaml",
                "extends: [[spectral:oas, recommended]]\nrules:\n  info-contact: false\n",
            ),
            (".oasdiff.yaml", "lang: en\nflatten-params: true\n"),
            (
                "migrations/001.sql",
                "CREATE TABLE IF NOT EXISTS t (id BIGINT PRIMARY KEY);\nCREATE INDEX idx_t ON t (id);\n",
            ),
            ("api/v2/users.yaml", HEAD_OPENAPI),
        ],
        "rename and edit configs",
    );

    let snap = LocalSnapshot::capture(&SnapshotRequest {
        repo: repo.path(),
        base: "HEAD~1",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snapshot");
    let facts = common::architecture::with_tools(|options| lint::collect(&snap, options));
    assert_changed_configs(&facts);

    let oasdiff = find_facts(&facts, "oasdiff");
    assert_eq!(oasdiff.files, ["api/v2/users.yaml"]);
    let all_findings: Vec<_> = oasdiff
        .diagnostics
        .iter()
        .chain(&oasdiff.introduced)
        .collect();
    assert!(
        !all_findings.is_empty(),
        "breaking changes detected across rename"
    );
    for d in &all_findings {
        assert_eq!(d.path, "api/v2/users.yaml");
        let r = d.code_ref.as_ref().expect("renamed spec anchored on HEAD");
        assert_eq!(r.side, SourceSide::Head);
        assert_eq!(r.path.as_str(), "api/v2/users.yaml");
    }

    let packets = packets_for(&snap, &facts);
    let renamed_reasons: Vec<&str> = packets
        .iter()
        .flat_map(|p| &p.fragments)
        .filter(|f| {
            f.code_ref.path.as_str() == "api/v2/users.yaml"
                && matches!(f.priority, Priority::Required | Priority::Refuting)
        })
        .flat_map(|f| f.reason_selected.iter().map(String::as_str))
        .collect();
    assert!(
        renamed_reasons
            .iter()
            .any(|r| r.starts_with("lint oasdiff error")),
        "{renamed_reasons:?}"
    );
}

#[test]
fn tool_and_parse_failures_surface_lint_unavailable_gaps_in_fake_review() {
    let base = [
        (
            "migrations/001.sql",
            "CREATE TABLE users (id BIGINT PRIMARY KEY);\n",
        ),
        ("api/users.yaml", BASE_OPENAPI),
    ];
    let head = [
        (
            "migrations/001.sql",
            "CREATE TABLE users (id BIGINT PRIMARY KEY);\nCREATE INDEX idx_users ON users (id);\n",
        ),
        ("api/users.yaml", HEAD_OPENAPI),
    ];
    let broken_facts = common::repo::collect_with(&base, &head, |tool| match tool {
        "squawk" | "vacuum" | "oasdiff" => {
            "printf 'corrupted non-json output'\nprintf 'tool crashed' >&2\nexit 2\n"
        }
        _ => STAND_IN,
    });
    for name in ["squawk", "vacuum", "oasdiff"] {
        let f = find_facts(&broken_facts, name);
        assert_eq!(f.status, BackendStatus::Failed, "{name} must fail: {f:?}");
    }

    let (_repo, snap) = make_snapshot(&base, &head);
    let packets = packets_for(&snap, &broken_facts);
    let gaps = context_gaps(&packets);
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

    let run_facts = empty_facts(broken_facts);
    let policy = default_policy();
    let planned = plan(&snap.snapshot.id, &snap.manifest, &policy, &run_facts);
    let reduced = reduce(&ReduceInput {
        plan: &planned,
        assessments: &[],
        evidence: &[],
        findings: &[],
        candidates: &[],
        task_gaps: &gaps,
        questions: &[],
        outcome: ExecutionOutcome::PlanExecuted,
        attention_threshold: DEFAULT_ATTENTION_THRESHOLD,
        now: Timestamp::constant(1_700_000_000, 0),
        block_on: &[],
    });
    assert_eq!(
        reduced.coverage,
        Coverage::Partial,
        "LINT_UNAVAILABLE keeps coverage PARTIAL without model calls"
    );

    let (_corrupt_repo, corrupt_snap) = make_snapshot(
        &[("api/users.yaml", BASE_OPENAPI)],
        &[("api/users.yaml", "openapi: [broken: yaml\n")],
    );
    let corrupt_facts =
        common::architecture::with_tools(|options| lint::collect(&corrupt_snap, options));
    for name in ["vacuum", "oasdiff"] {
        let f = find_facts(&corrupt_facts, name);
        assert_eq!(f.status, BackendStatus::Failed, "{name}: {f:?}");
    }
}

#[test]
fn emptied_openapi_and_viper_config_edge_cases_are_handled_by_pinned_tools() {
    let base = [
        ("api/users.yaml", BASE_OPENAPI),
        ("vacuum.conf.yml", "lint:\n  ruleset: ./rules/api.yaml\n"),
        ("rules/api.yaml", "extends: ./nested.yaml\n"),
        (
            "rules/nested.yaml",
            "extends: [[spectral:oas, recommended]]\n",
        ),
    ];
    let head = [
        ("api/users.yaml", "{}\n"),
        ("vacuum.conf.yml", "lint:\n  ruleset: ./rules/api.yaml\n"),
        ("rules/api.yaml", "extends: ./nested.yaml\n"),
        (
            "rules/nested.yaml",
            "extends: [[spectral:oas, recommended]]\nrules: {}\n",
        ),
        (
            ".oasdiff.yaml",
            "template: 123\nerr-ignore: /nonexistent_outside_repo\n",
        ),
    ];
    let (_repo, snap) = make_snapshot(&base, &head);
    let facts = common::architecture::with_tools(|options| lint::collect(&snap, options));

    let vacuum = find_facts(&facts, "vacuum");
    assert_eq!(
        vacuum.status,
        BackendStatus::Failed,
        "emptied OpenAPI spec must fail vacuum rather than skip: {vacuum:?}"
    );
    assert!(
        vacuum.limitations.iter().any(|l| {
            l.contains("linter configuration changed in this diff")
                && l.contains("rules/nested.yaml")
        }),
        "nested extends ruleset tracked in changed_config: {:?}",
        vacuum.limitations
    );

    let oasdiff = find_facts(&facts, "oasdiff");
    assert_eq!(
        oasdiff.status,
        BackendStatus::Ready,
        "mixed-type .oasdiff.yaml must be isolated rather than reading /nonexistent_outside_repo: {oasdiff:?}"
    );
    assert!(
        oasdiff
            .limitations
            .iter()
            .any(|l| l.contains("oasdiff configuration references paths outside")),
        "{:?}",
        oasdiff.limitations
    );
    assert!(
        oasdiff
            .diagnostics
            .iter()
            .chain(&oasdiff.introduced)
            .any(|d| d.code.as_deref() == Some("api-path-removed-without-deprecation")),
        "emptied OpenAPI spec reports removed endpoints in oasdiff: {oasdiff:?}"
    );
    contracts::assert_squawk_exclusions_and_dotless_oasdiff_config();
}

#[test]
fn a_linter_runs_in_batches_and_keeps_what_each_batch_found() {
    let texts: Vec<(String, &str)> = (0..250)
        .map(|i| (format!("app/m{i:03}.py"), "x = 1\ny = 2\n"))
        .collect();
    let head: Vec<(&str, &str)> = texts.iter().map(|(p, t)| (p.as_str(), *t)).collect();
    let facts = collect(&[("README.md", "init\n")], &head);
    let ruff = find_facts(&facts, "ruff");
    assert_eq!(ruff.status, BackendStatus::Ready, "{:?}", ruff.limitations);
    assert_eq!(ruff.files.len(), 250);
    // The stand-in reports the last file it is given: one per batch of 200.
    let found: Vec<&str> = ruff.diagnostics.iter().map(|d| d.path.as_str()).collect();
    assert_eq!(found, ["app/m199.py", "app/m249.py"]);
}
