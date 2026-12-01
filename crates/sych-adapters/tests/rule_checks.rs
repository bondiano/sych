//! Deterministic `forbid_edge` and `forbid_symbol` matchers over 4-language SCIP fixtures and
//! pinned Git ASTs, including three-valued `UNKNOWN` honesty under partial or missing SCIP indexes.

use std::collections::BTreeSet;

use sych_adapters::architecture::scip_symbol_candidates;
use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::{rule_checks, syntax};
use sych_core::config::{EffectiveConfig, PolicyFiles, PolicyInput, Rule, ServerInput};
use sych_core::rule_checks::{
    RuleChecksInput, RuleChecksOutput, ScipProject, evaluate_rule_checks,
};
use sych_core::{
    BackendStatus, Completeness, DEFAULT_ATTENTION_THRESHOLD, ExecutionOutcome, Language,
    ObligationStatus, ReduceInput, Reduced, ReviewLanguage, RunFacts, SourceSide, Timestamp, plan,
    reduce,
};

mod common;
#[path = "rule_checks/round2.rs"]
mod round2;
#[path = "rule_checks/round3.rs"]
mod round3;
#[path = "rule_checks/round4.rs"]
mod round4;
#[path = "rule_checks/round4_edge_gaps.rs"]
mod round4_edge_gaps;
#[path = "rule_checks/round4_effects.rs"]
mod round4_effects;
#[path = "rule_checks/round4_symbols.rs"]
mod round4_symbols;
#[path = "rule_checks/round5.rs"]
mod round5;
#[path = "rule_checks/round6.rs"]
mod round6;
#[path = "rule_checks/round7.rs"]
mod round7;
#[path = "rule_checks/round8.rs"]
mod round8;
#[path = "rule_checks/wrapper_and_gaps.rs"]
mod wrapper_and_gaps;

use common::architecture::{LANGUAGES, fixture, fixture_dir, snapshot, sources};

pub(crate) fn run_rule_checks(
    snap: &LocalSnapshot,
    rules_yaml: &str,
    scip_projects: Vec<ScipProject>,
) -> (Vec<Rule>, RuleChecksOutput, Reduced) {
    let mut files = PolicyFiles::default();
    files.files.insert(
        ".sych/config.yaml".parse().expect("path"),
        b"schema_version: 1\nreview:\n  profiles: [project_rules]\n".to_vec(),
    );
    files.files.insert(
        ".sych/rules.yaml".parse().expect("path"),
        rules_yaml.as_bytes().to_vec(),
    );
    let effective = EffectiveConfig::build(
        &ServerInput {
            origin: "<engine>",
            text: None,
        },
        &PolicyInput {
            origin: "refs/heads/main",
            files: &files,
        },
    )
    .expect("valid policy");
    let facts = RunFacts {
        syntax: syntax::collect(snap, &effective.repository.effects),
        ..RunFacts::default()
    };
    let review_plan = plan(
        &snap.snapshot.id,
        &snap.manifest,
        &effective.repository,
        &facts,
    );
    let rules = effective.repository.rules.clone();
    let check_facts = rule_checks::collect(snap, &rules, scip_projects);
    let now = Timestamp::UNIX_EPOCH;
    let out = evaluate_rule_checks(&RuleChecksInput {
        snapshot: &snap.snapshot,
        manifest: &snap.manifest,
        plan: &review_plan,
        facts: &facts,
        check_facts: &check_facts,
        reader: snap,
        language: ReviewLanguage::En,
        now,
    });
    let reduced = reduce(&ReduceInput {
        plan: &review_plan,
        assessments: &out.assessments,
        evidence: &out.evidence,
        findings: &out.findings,
        candidates: &[],
        task_gaps: &[],
        questions: &out.questions,
        outcome: ExecutionOutcome::PlanExecuted,
        attention_threshold: DEFAULT_ATTENTION_THRESHOLD,
        now,
        block_on: &[],
    });
    (rules, out, reduced)
}

fn app_and_queue_patterns(language: Language) -> (&'static str, &'static str, &'static str) {
    match language {
        Language::Rust => ("src/app.rs", "src/queue.rs", "src/app.rs"),
        Language::Go => ("app/**", "queue/**", "app/app.go"),
        Language::Typescript => ("src/app.ts", "src/queue.ts", "src/app.ts"),
        Language::Python => ("fx/app.py", "fx/queue.py", "fx/app.py"),
    }
}

#[test]
fn forbid_edge_catches_violations_across_all_four_languages() {
    for (language, name) in LANGUAGES {
        let dir = fixture_dir(name, "smelly");
        let (_repo, snap) = snapshot(&sources(&dir));
        let built = fixture(language, name, "smelly");
        let scip_proj =
            rule_checks::scip_project_from_built(&snap, language, String::new(), built, Vec::new());
        let (app_pat, queue_pat, app_file) = app_and_queue_patterns(language);
        let rules_violate = format!(
            "schema_version: 1\nrules:\n  - id: ARCH-NO-QUEUE\n    version: 1\n    title: App must not depend on queue directly\n    kind: invariant\n    required: true\n    severity_on_violation: high\n    owner: arch\n    statement: App must not use queue directly.\n    check:\n      kind: forbid_edge\n      from: [\"{app_pat}\"]\n      to: [\"{queue_pat}\"]\n"
        );
        let (_, _, violated) = run_rule_checks(&snap, &rules_violate, vec![scip_proj]);
        assert_eq!(
            violated.obligations[0].obligation.status,
            ObligationStatus::Violated,
            "{name}: {:?}",
            violated.obligations[0].obligation.status
        );
        assert_eq!(violated.findings.len(), 1, "{name}");
        assert!(
            violated.findings[0]
                .anchors
                .iter()
                .all(|a| a.path.as_str() == app_file && a.side == SourceSide::Head),
            "{name}: {:?}",
            violated.findings[0].anchors
        );
        let (expected_oid, _) = snap
            .blob(SourceSide::Head, &app_file.parse().expect("path"))
            .expect("blob");
        assert_eq!(
            violated.findings[0].anchors[0].blob_oid, expected_oid,
            "{name}"
        );
    }
}

#[test]
fn forbid_edge_proves_clean_and_stays_unknown_on_partial_or_missing_scip() {
    for (language, name) in LANGUAGES {
        let (app_pat, queue_pat, _) = app_and_queue_patterns(language);
        let rules_clean = format!(
            "schema_version: 1\nrules:\n  - id: ARCH-QUEUE-INDEP\n    version: 1\n    title: Queue stays independent of app\n    kind: invariant\n    required: true\n    severity_on_violation: high\n    owner: arch\n    statement: Queue must not depend on app.\n    check:\n      kind: forbid_edge\n      from: [\"{queue_pat}\"]\n      to: [\"{app_pat}\"]\n"
        );
        let dir_clean = fixture_dir(name, "clean");
        let (_repo_clean, snap_clean) = snapshot(&sources(&dir_clean));
        let scip_clean = rule_checks::scip_project_from_built(
            &snap_clean,
            language,
            String::new(),
            fixture(language, name, "clean"),
            Vec::new(),
        );
        let (_, out_clean, supported) =
            run_rule_checks(&snap_clean, &rules_clean, vec![scip_clean]);
        assert_eq!(
            supported.obligations[0].obligation.status,
            ObligationStatus::Supported,
            "{name}"
        );
        assert_eq!(
            out_clean.evidence[0].completeness,
            Completeness::CompleteForQuery,
            "{name}"
        );

        let mut partial_scip = rule_checks::scip_project_from_built(
            &snap_clean,
            language,
            String::new(),
            fixture(language, name, "clean"),
            Vec::new(),
        );
        partial_scip.unresolved = 2;
        let (_, _, unknown_partial) =
            run_rule_checks(&snap_clean, &rules_clean, vec![partial_scip]);
        assert!(
            matches!(
                &unknown_partial.obligations[0].obligation.status,
                ObligationStatus::Unknown { reason_code, .. } if reason_code == "SCIP_INDEX_PARTIAL"
            ),
            "{name}: {:?}",
            unknown_partial.obligations[0].obligation.status
        );

        let (_, _, unknown_missing) = run_rule_checks(&snap_clean, &rules_clean, Vec::new());
        assert!(
            matches!(
                &unknown_missing.obligations[0].obligation.status,
                ObligationStatus::Unknown { reason_code, .. } if reason_code == "SCIP_INDEX_UNAVAILABLE"
            ),
            "{name}: {:?}",
            unknown_missing.obligations[0].obligation.status
        );
    }
}

#[test]
fn forbid_symbol_catches_scip_occurrences_across_all_four_languages() {
    for (language, name) in LANGUAGES {
        let dir = fixture_dir(name, "smelly");
        let (_repo, snap) = snapshot(&sources(&dir));
        let built = fixture(language, name, "smelly");
        let scip_proj =
            rule_checks::scip_project_from_built(&snap, language, String::new(), built, Vec::new());
        let (lang_str, forbidden_sym, app_file) = match language {
            Language::Rust => ("rust", "Queue::new", "src/app.rs"),
            Language::Go => ("go", "example.com/fx/queue.New", "app/app.go"),
            Language::Typescript => ("typescript", "Inventory.m0", "src/app.ts"),
            Language::Python => ("python", "fx.queue.Queue", "fx/app.py"),
        };
        let rules_yaml = format!(
            "schema_version: 1\nrules:\n  - id: SYM-01\n    version: 1\n    title: Forbidden symbol in app\n    kind: invariant\n    required: true\n    severity_on_violation: medium\n    owner: sec\n    statement: Do not call {forbidden_sym} in app.\n    applies_to:\n      paths: [\"{app_file}\"]\n    check:\n      kind: forbid_symbol\n      languages: [{lang_str}]\n      symbols: [\"{forbidden_sym}\"]\n"
        );
        let (_, _, result) = run_rule_checks(&snap, &rules_yaml, vec![scip_proj]);
        assert_eq!(
            result.obligations[0].obligation.status,
            ObligationStatus::Violated,
            "{name}"
        );
        assert_eq!(
            result.findings[0].anchors[0].path.as_str(),
            app_file,
            "{name}"
        );
    }
}

#[test]
fn scip_symbol_candidates_normalize_stdlib_and_package_descriptors() {
    let rust = scip_symbol_candidates(Language::Rust, "rust-analyzer cargo std 1.80.0 env/var().");
    assert!(rust.contains(&"std::env::var".to_owned()), "{rust:?}");

    let hyphen = scip_symbol_candidates(
        Language::Rust,
        "rust-analyzer cargo tokio-util 0.7.0 codec/Framed#",
    );
    assert!(
        hyphen.contains(&"tokio_util::codec::Framed".to_owned())
            && hyphen.contains(&"tokio-util::codec::Framed".to_owned()),
        "{hyphen:?}"
    );

    let dir = fixture_dir("rust", "smelly");
    let (_repo, snap) = snapshot(&sources(&dir));
    let scip_proj = rule_checks::scip_project_from_built(
        &snap,
        Language::Rust,
        String::new(),
        fixture(Language::Rust, "rust", "smelly"),
        Vec::new(),
    );
    let crate_rules = "schema_version: 1\nrules:\n  - id: CRATE-EDGE\n    version: 1\n    title: crate selector edge\n    kind: invariant\n    required: true\n    severity_on_violation: high\n    owner: arch\n    statement: crate::app must not depend on crate::queue.\n    check:\n      kind: forbid_edge\n      from: [\"crate::app\"]\n      to: [\"crate::queue\"]\n  - id: CRATE-SYM\n    version: 1\n    title: crate selector symbol\n    kind: invariant\n    required: true\n    severity_on_violation: medium\n    owner: sec\n    statement: No crate::queue::Queue::new in app.\n    applies_to: { paths: [\"src/app.rs\"] }\n    check:\n      kind: forbid_symbol\n      languages: [rust]\n      symbols: [\"crate::queue::Queue::new\"]\n";
    let (_, _, r_crate) = run_rule_checks(&snap, crate_rules, vec![scip_proj]);
    assert_eq!(
        r_crate.obligations[0].obligation.status,
        ObligationStatus::Violated
    );
    assert_eq!(
        r_crate.obligations[1].obligation.status,
        ObligationStatus::Violated
    );

    let go = scip_symbol_candidates(
        Language::Go,
        "scip-go gomod golang.org/toolchain go1.24 os/exec/Command().",
    );
    assert!(go.contains(&"os/exec.Command".to_owned()), "{go:?}");

    let ts = scip_symbol_candidates(
        Language::Typescript,
        "scip-typescript npm @types/node 20.0.0 `node:child_process`/execSync().",
    );
    assert!(
        ts.contains(&"node:child_process.execSync".to_owned())
            && ts.contains(&"child_process.execSync".to_owned()),
        "{ts:?}"
    );

    let py = scip_symbol_candidates(
        Language::Python,
        "scip-python python stdlib 3.12 subprocess/Popen#",
    );
    assert!(py.contains(&"subprocess.Popen".to_owned()), "{py:?}");
}

fn multi_language_ast_snapshot() -> (tempfile::TempDir, LocalSnapshot) {
    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(
        repo.path(),
        &[
            (
                "src/lib.rs",
                "pub fn untouched() -> Option<String> {\n    std::env::var(\"LEGACY\").ok()\n}\n\npub fn handler() -> usize {\n    1\n}\n",
            ),
            (
                "pkg/run.go",
                "package pkg\n\nimport \"os\"\n\nfunc Legacy() string {\n\treturn os.Getenv(\"LEGACY\")\n}\n\nfunc Handle() int {\n\treturn 1\n}\n",
            ),
            (
                "web/app.ts",
                "export function legacy(): string | undefined {\n  return process.env.LEGACY;\n}\n\nexport function handle(): number {\n  return 1;\n}\n",
            ),
            (
                "app/main.py",
                "import os\n\ndef legacy() -> str:\n    return os.getenv('LEGACY', '')\n\ndef handle() -> int:\n    return 1\n",
            ),
        ],
        "base",
    );
    common::repo::commit(
        repo.path(),
        &[
            (
                "src/lib.rs",
                "pub fn untouched() -> Option<String> {\n    std::env::var(\"LEGACY\").ok()\n}\n\npub fn handler() -> usize {\n    2\n}\n",
            ),
            (
                "pkg/run.go",
                "package pkg\n\nimport osalias \"os\"\n\nfunc Legacy() string {\n\treturn osalias.Getenv(\"LEGACY\")\n}\n\nfunc Handle() int {\n\t_ = osalias.Getenv(\"NEW\")\n\treturn 2\n}\n",
            ),
            (
                "web/app.ts",
                "import { execSync as runCmd } from \"node:child_process\";\n\nexport function legacy(): string | undefined {\n  return process.env.LEGACY;\n}\n\nexport function handle(): number {\n  runCmd(\"true\");\n  return 2;\n}\n",
            ),
            (
                "app/main.py",
                "import os as _os\n\ndef legacy() -> str:\n    return _os.getenv('LEGACY', '')\n\ndef handle() -> int:\n    _os.getenv('NEW')\n    return 2\n",
            ),
        ],
        "head",
    );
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
fn forbid_symbol_catches_ast_aliased_imports_only_in_changed_constructs_and_stays_honest_without_scip()
 {
    let (_repo, snap) = multi_language_ast_snapshot();
    let rules_yaml = r#"
schema_version: 1
rules:
  - id: RUST-NO-ENV
    version: 1
    title: No env::var in changed Rust functions
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: sec
    statement: Changed Rust code does not read env::var.
    applies_to: { paths: ["src/**"] }
    check: { kind: forbid_symbol, languages: [rust], symbols: ["std::env::var"] }
  - id: GO-NO-ENV
    version: 1
    title: No os.Getenv in Go
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: sec
    statement: Changed Go code does not read os.Getenv.
    applies_to: { paths: ["pkg/**"] }
    check: { kind: forbid_symbol, languages: [go], symbols: ["os.Getenv"] }
  - id: TS-NO-EXEC
    version: 1
    title: No child_process.execSync in TS
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Changed TypeScript code does not call child_process.execSync.
    applies_to: { paths: ["web/**"] }
    check: { kind: forbid_symbol, languages: [typescript], symbols: ["child_process.execSync"] }
  - id: PY-NO-GETENV
    version: 1
    title: No os.getenv in Python
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: sec
    statement: Changed Python code does not call os.getenv.
    applies_to: { paths: ["app/**"] }
    check: { kind: forbid_symbol, languages: [python], symbols: ["os.getenv"] }
"#;

    let (_, _, result) = run_rule_checks(
        &snap,
        rules_yaml,
        vec![ScipProject {
            language: Language::Rust,
            project: String::new(),
            status: BackendStatus::Failed,
            limitations: vec!["rust-analyzer not run".into()],
            model: None,
            indexed_paths: BTreeSet::new(),
            unparsed: Vec::new(),
            unresolved: 0,
            unknowns: Vec::new(),
            symbol_uses: Vec::new(),
            local_positions: BTreeSet::new(),
            unresolved_calls: Vec::new(),
        }],
    );

    let by_rule = |id: &str| {
        result
            .obligations
            .iter()
            .find(|o| o.obligation.rule_id == id)
            .expect(id)
    };
    assert!(
        matches!(
            &by_rule("RUST-NO-ENV").obligation.status,
            ObligationStatus::Unknown { reason_code, .. } if reason_code == "SCIP_INDEX_UNAVAILABLE"
        ),
        "{:?}",
        by_rule("RUST-NO-ENV").obligation.status
    );
    assert_eq!(
        by_rule("GO-NO-ENV").obligation.status,
        ObligationStatus::Violated
    );
    assert_eq!(
        by_rule("TS-NO-EXEC").obligation.status,
        ObligationStatus::Violated
    );
    assert_eq!(
        by_rule("PY-NO-GETENV").obligation.status,
        ObligationStatus::Violated
    );
}
