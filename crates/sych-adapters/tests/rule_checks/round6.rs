//! Regression tests for Round 6 Spec Review fixes:
//! 1. `eval_require_companion` excluding files with truncated (`>200` facts) or missing/failed
//!    `HEAD` `SyntaxFacts` from absence-based violations (`EFFECT_UNRESOLVED` instead of false
//!    `VIOLATED`), and anchoring only complete files when another file in scope violates.
//! 2. AST symbol extractors across Go, Python, TypeScript/JavaScript, and Rust emitting only
//!    resolved import-target candidates when the root identifier has an import alias in scope,
//!    preventing false `VIOLATED` when a local import alias collides with a forbidden name.

use std::fmt::Write;
use std::path::Path;

use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::{rule_checks, syntax};
use sych_core::config::{EffectiveConfig, PolicyFiles, PolicyInput, ServerInput};
use sych_core::effects::{bindings, ledger};
use sych_core::rule_checks::{RuleCheckFacts, RuleChecksInput, ScipProject, evaluate_rule_checks};
use sych_core::{Language, ObligationStatus, ReviewLanguage, RunFacts, Timestamp, plan};

use super::round4::{encode_scip_index, occ};
use super::round4_effects::run_effects_full;
use super::{common, run_rule_checks};

fn make_snap(base: &[(&str, &str)], head: &[(&str, &str)]) -> (tempfile::TempDir, LocalSnapshot) {
    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(repo.path(), base, "base");
    common::repo::commit(repo.path(), head, "head");
    let snap = LocalSnapshot::capture(&SnapshotRequest {
        repo: repo.path(),
        base: "HEAD~1",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snap");
    (repo, snap)
}

fn build_over_200_facts_go_source() -> String {
    let mut src = String::from(
        "package pkg\nimport (\n\t\"context\"\n\t\"database/sql\"\n\t\"net/http\"\n\t\"os\"\n)\n\
         func SaveBig(ctx context.Context, tx *sql.Tx) error {\n\
         \t_, _ = tx.ExecContext(ctx, \"INSERT INTO orders VALUES (1)\")\n",
    );
    for i in 0..205 {
        let _ = writeln!(src, "\t_ = os.WriteFile(\"f{i}\", nil, 0600)");
    }
    src.push_str("\t_, _ = http.Post(\"https://audit.internal/events\", \"application/json\", nil)\n\treturn nil\n}\n");
    src
}

const COMPANION_TRUNCATED_RULES: &str = r#"
schema_version: 1
rules:
  - id: COMPANION-TRUNCATED
    version: 1
    title: ExecContext requires http.Post
    kind: invariant
    required: true
    severity_on_violation: high
    owner: orders
    statement: Every ExecContext requires http.Post in the same function.
    applies_to: { paths: ["pkg/**"] }
    check:
      kind: effect
      rule: { kind: require_companion, trigger_effects: ["ExecContext"], required_effects: ["http.Post"] }
"#;

fn assert_complete_violation_excludes_incomplete_file(big_go: &str) {
    let (_repo_b, snap_b) = make_snap(
        &[
            ("pkg/big.go", "package pkg\n"),
            ("pkg/bad.go", "package pkg\n"),
        ],
        &[
            ("pkg/big.go", big_go),
            (
                "pkg/bad.go",
                "package pkg\nimport (\n\t\"context\"\n\t\"database/sql\"\n)\nfunc SaveBad(ctx context.Context, tx *sql.Tx) {\n\t_, _ = tx.ExecContext(ctx, \"INSERT INTO orders VALUES (2)\")\n}\n",
            ),
        ],
    );
    let mut pf = PolicyFiles::default();
    pf.files.insert(
        ".sych/config.yaml".parse().expect("p"),
        b"schema_version: 1\nreview:\n  profiles: [project_rules]\n".to_vec(),
    );
    pf.files.insert(
        ".sych/rules.yaml".parse().expect("p"),
        COMPANION_TRUNCATED_RULES.as_bytes().to_vec(),
    );
    let effective = EffectiveConfig::build(
        &ServerInput {
            origin: "<engine>",
            text: None,
        },
        &PolicyInput {
            origin: "refs/heads/main",
            files: &pf,
        },
    )
    .expect("effective");
    let syn = syntax::collect(&snap_b, &[]);
    let eff_ledger = ledger(
        &snap_b.snapshot.id,
        &snap_b.manifest,
        &syn,
        &[],
        bindings(&[], &snap_b.manifest),
    );
    let facts_b = RunFacts {
        syntax: syn,
        ledger: eff_ledger.clone(),
        ..RunFacts::default()
    };
    let plan_b = plan(
        &snap_b.snapshot.id,
        &snap_b.manifest,
        &effective.repository,
        &facts_b,
    );
    let out_b = evaluate_rule_checks(&RuleChecksInput {
        snapshot: &snap_b.snapshot,
        manifest: &snap_b.manifest,
        plan: &plan_b,
        facts: &facts_b,
        check_facts: &RuleCheckFacts::default(),
        reader: &snap_b,
        language: ReviewLanguage::En,
        now: Timestamp::UNIX_EPOCH,
    });
    assert_eq!(out_b.assessments[0].status, ObligationStatus::Violated);
    assert!(
        out_b.evidence[0]
            .code_refs
            .iter()
            .all(|r| r.path.as_str() == "pkg/bad.go"),
        "incomplete pkg/big.go must not be anchored in violation refs: {:?}",
        out_b.evidence[0].code_refs
    );

    let out_missing = evaluate_rule_checks(&RuleChecksInput {
        snapshot: &snap_b.snapshot,
        manifest: &snap_b.manifest,
        plan: &plan_b,
        facts: &RunFacts {
            syntax: Vec::new(),
            ledger: eff_ledger,
            ..RunFacts::default()
        },
        check_facts: &RuleCheckFacts::default(),
        reader: &snap_b,
        language: ReviewLanguage::En,
        now: Timestamp::UNIX_EPOCH,
    });
    assert!(
        matches!(
            &out_missing.assessments[0].status,
            ObligationStatus::Unknown { reason_code, .. } if reason_code == "EFFECT_UNRESOLVED"
        ),
        "missing SyntaxFacts with LedgerEntry trigger must be UNKNOWN, got {:?}",
        out_missing.assessments[0].status
    );
}

#[test]
fn require_companion_excludes_truncated_or_missing_syntax_files_from_violations() {
    let big_go = build_over_200_facts_go_source();
    let (_repo_a, snap_a) = make_snap(
        &[("pkg/big.go", "package pkg\n")],
        &[("pkg/big.go", &big_go)],
    );
    let red_a = run_effects_full(&snap_a, COMPANION_TRUNCATED_RULES, "");
    assert!(
        matches!(
            &red_a.obligations[0].obligation.status,
            ObligationStatus::Unknown { reason_code, .. } if reason_code == "EFFECT_UNRESOLVED"
        ),
        "truncated >200-fact file must be UNKNOWN(EFFECT_UNRESOLVED), got {:?}",
        red_a.obligations[0].obligation.status
    );
    assert_complete_violation_excludes_incomplete_file(&big_go);
}

fn rust_go_alias_projects(snap: &LocalSnapshot, root: &Path) -> Vec<ScipProject> {
    let rs_idx = encode_scip_index(&[
        (
            "src/lib.rs",
            true,
            &[occ(
                [0, 8, 15],
                "rust-analyzer cargo fx 0.1.0 lib/safe_rt/",
                true,
            )],
        ),
        (
            "src/safe_rt.rs",
            true,
            &[occ(
                [1, 11, 14],
                "rust-analyzer cargo fx 0.1.0 lib/safe_rt/env/var().",
                true,
            )],
        ),
    ]);
    let go_idx = encode_scip_index(&[
        (
            "pkg/app.go",
            true,
            &[occ(
                [0, 8, 11],
                "scip-go gomod example.com/fx . `example.com/fx/pkg`/",
                true,
            )],
        ),
        (
            "runtime/rt.go",
            true,
            &[occ(
                [0, 8, 15],
                "scip-go gomod example.com/fx . `example.com/fx/runtime`/",
                true,
            )],
        ),
    ]);
    vec![
        rule_checks::scip_project_from_built(
            snap,
            Language::Rust,
            String::new(),
            common::architecture::built(Language::Rust, &rs_idx, root),
            Vec::new(),
        ),
        rule_checks::scip_project_from_built(
            snap,
            Language::Go,
            String::new(),
            common::architecture::built(Language::Go, &go_idx, root),
            Vec::new(),
        ),
    ]
}

fn ts_alias_index() -> Vec<u8> {
    encode_scip_index(&[
        (
            "web/app.ts",
            false,
            &[
                occ(
                    [0, 0, 1],
                    "scip-typescript npm fx 1.0.0 web/`app.ts`/",
                    true,
                ),
                occ(
                    [3, 20, 23],
                    "scip-typescript npm fx 1.0.0 web/`fake.ts`/env.",
                    false,
                ),
                occ(
                    [3, 24, 30],
                    "scip-typescript npm fx 1.0.0 web/`fake.ts`/env.SECRET.",
                    false,
                ),
            ],
        ),
        (
            "web/sandbox.ts",
            false,
            &[occ(
                [0, 16, 24],
                "scip-typescript npm fx 1.0.0 web/`sandbox.ts`/safeEval().",
                true,
            )],
        ),
        (
            "web/fake.ts",
            false,
            &[
                occ(
                    [0, 13, 16],
                    "scip-typescript npm fx 1.0.0 web/`fake.ts`/env.",
                    true,
                ),
                occ(
                    [0, 21, 27],
                    "scip-typescript npm fx 1.0.0 web/`fake.ts`/env.SECRET.",
                    true,
                ),
            ],
        ),
    ])
}

fn py_alias_index() -> Vec<u8> {
    encode_scip_index(&[
        (
            "fx/app.py",
            false,
            &[
                occ(
                    [0, 0, 1],
                    "scip-python python fx 0 `fx.app`/__init__:",
                    true,
                ),
                occ(
                    [3, 11, 16],
                    "scip-python python fx 0 `fx.safe`/parse().",
                    false,
                ),
                occ(
                    [3, 20, 26],
                    "scip-python python fx 0 `fx.company_runtime`/getenv().",
                    false,
                ),
            ],
        ),
        (
            "fx/eval_alias.py",
            false,
            &[
                occ(
                    [0, 0, 1],
                    "scip-python python fx 0 `fx.eval_alias`/__init__:",
                    true,
                ),
                occ(
                    [2, 11, 15],
                    "scip-python python fx 0 `fx.safe`/parse().",
                    false,
                ),
            ],
        ),
        (
            "fx/company_runtime.py",
            false,
            &[occ(
                [0, 4, 10],
                "scip-python python fx 0 `fx.company_runtime`/getenv().",
                true,
            )],
        ),
        (
            "fx/safe.py",
            false,
            &[occ(
                [0, 4, 9],
                "scip-python python fx 0 `fx.safe`/parse().",
                true,
            )],
        ),
    ])
}

fn build_alias_collision_projects(snap: &LocalSnapshot, root: &Path) -> Vec<ScipProject> {
    let mut projects = rust_go_alias_projects(snap, root);
    let ts_idx = ts_alias_index();
    let py_idx = py_alias_index();
    projects.push(rule_checks::scip_project_from_built(
        snap,
        Language::Typescript,
        String::new(),
        common::architecture::built(Language::Typescript, &ts_idx, root),
        Vec::new(),
    ));
    projects.push(rule_checks::scip_project_from_built(
        snap,
        Language::Python,
        String::new(),
        common::architecture::built(Language::Python, &py_idx, root),
        Vec::new(),
    ));
    projects
}

const ALIAS_COLLISION_RULES: &str = r#"
schema_version: 1
rules:
  - id: RS-SAFE-STD-ALIAS
    version: 1
    title: Safe Rust std alias does not match std::env::var or std::println!
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Real std::env::var and std::println! are forbidden.
    applies_to: { paths: ["src/lib.rs"] }
    check: { kind: forbid_symbol, languages: [rust], symbols: ["std::env::var", "std::println!"] }
  - id: RS-TARGET-MATCHES
    version: 1
    title: Underlying safe_rt::env::var target still matches
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: safe_rt::env::var is matched by its resolved target.
    applies_to: { paths: ["src/lib.rs"] }
    check: { kind: forbid_symbol, languages: [rust], symbols: ["safe_rt::env::var"] }
  - id: GO-SAFE-OS-ALIAS
    version: 1
    title: Safe Go os alias does not match os.Getenv
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Real os.Getenv is forbidden.
    applies_to: { paths: ["pkg/app.go"] }
    check: { kind: forbid_symbol, languages: [go], symbols: ["os.Getenv", "os.**"] }
  - id: GO-TARGET-MATCHES
    version: 1
    title: Underlying example.com/fx/runtime.Getenv matches
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Resolved Go package target matches.
    applies_to: { paths: ["pkg/app.go"] }
    check: { kind: forbid_symbol, languages: [go], symbols: ["example.com/fx/runtime.Getenv"] }
  - id: TS-SAFE-EVAL-PROCESS-ALIAS
    version: 1
    title: Safe TS eval/process aliases do not match globals
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Global eval and process.env are forbidden.
    applies_to: { paths: ["web/app.ts"] }
    check: { kind: forbid_symbol, languages: [typescript], symbols: ["eval", "process.env", "process.**"] }
  - id: TS-TARGET-MATCHES
    version: 1
    title: Underlying TS sandbox/fake targets match
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Resolved TS import targets match.
    applies_to: { paths: ["web/app.ts"] }
    check: { kind: forbid_symbol, languages: [typescript], symbols: ["./sandbox.safeEval"] }
  - id: PY-SAFE-OS-EVAL-ALIAS
    version: 1
    title: Safe Python os/Popen aliases reach Supported
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Real os.getenv and Popen are forbidden.
    applies_to: { paths: ["fx/app.py"] }
    check: { kind: forbid_symbol, languages: [python], symbols: ["os.getenv", "Popen"] }
  - id: PY-SAFE-EVAL-ALIAS-NOT-VIOLATED
    version: 1
    title: Safe Python eval alias is never falsely Violated
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Builtin eval is forbidden.
    applies_to: { paths: ["fx/eval_alias.py"] }
    check: { kind: forbid_symbol, languages: [python], symbols: ["eval"] }
  - id: PY-TARGET-MATCHES
    version: 1
    title: Underlying Python company_runtime/safe targets match
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Resolved Python import targets match.
    applies_to: { paths: ["fx/app.py"] }
    check: { kind: forbid_symbol, languages: [python], symbols: ["fx.company_runtime.getenv"] }
"#;

#[test]
fn forbid_symbol_import_aliases_colliding_with_forbidden_names_do_not_false_positive() {
    let base = [
        (
            "src/safe_rt.rs",
            "pub mod env {\n    pub fn var(_k: &str) -> &'static str { \"ok\" }\n}\nmacro_rules! log_line { ($($t:tt)*) => {}; }\npub(crate) use log_line as println;\n",
        ),
        ("src/lib.rs", "pub mod safe_rt;\n"),
        (
            "runtime/rt.go",
            "package runtime\ntype EnvT struct{}\nfunc (EnvT) Get(k string) string { return k }\nvar Env EnvT\nfunc Getenv(k string) string { return k }\n",
        ),
        ("pkg/app.go", "package pkg\n"),
        (
            "web/sandbox.ts",
            "export function safeEval(x: string): string { return x; }\n",
        ),
        ("web/fake.ts", "export const env = { SECRET: 'none' };\n"),
        ("web/app.ts", "export const init = 0;\n"),
        ("fx/company_runtime.py", "def getenv(k):\n    return k\n"),
        ("fx/safe.py", "def parse(x):\n    return x\n"),
        ("fx/app.py", "X = 0\n"),
        ("fx/eval_alias.py", "X = 0\n"),
    ];
    let head = [
        (
            "src/lib.rs",
            "pub mod safe_rt;\nuse crate::safe_rt as std;\npub fn read_cfg() -> &'static str {\n    std::println!(\"checking\");\n    std::env::var(\"KEY\")\n}\n",
        ),
        (
            "pkg/app.go",
            "package pkg\nimport os \"example.com/fx/runtime\"\nfunc Read() string {\n\t_ = os.Env.Get(\"A\")\n\treturn os.Getenv(\"KEY\")\n}\n",
        ),
        (
            "web/app.ts",
            "import { safeEval as eval } from './sandbox';\nimport * as process from './fake';\nexport function run(input: string): string {\n  const s = process.env.SECRET;\n  return eval(input + s);\n}\n",
        ),
        (
            "fx/app.py",
            "import fx.company_runtime as os\nfrom fx.safe import parse as Popen\ndef run(x):\n    return Popen(os.getenv(x))\n",
        ),
        (
            "fx/eval_alias.py",
            "from fx.safe import parse as eval\ndef run(x):\n    return eval(x)\n",
        ),
    ];
    let (repo, snap) = make_snap(&base, &head);
    let projects = build_alias_collision_projects(&snap, repo.path());
    let (_, _, res) = run_rule_checks(&snap, ALIAS_COLLISION_RULES, projects);
    let status = |id: &str| {
        &res.obligations
            .iter()
            .find(|o| o.obligation.rule_id == id)
            .expect(id)
            .obligation
            .status
    };

    for safe_id in [
        "RS-SAFE-STD-ALIAS",
        "GO-SAFE-OS-ALIAS",
        "TS-SAFE-EVAL-PROCESS-ALIAS",
        "PY-SAFE-OS-EVAL-ALIAS",
    ] {
        assert_eq!(
            status(safe_id),
            &ObligationStatus::Supported,
            "{safe_id}: {:?}",
            status(safe_id)
        );
    }
    assert_ne!(
        status("PY-SAFE-EVAL-ALIAS-NOT-VIOLATED"),
        &ObligationStatus::Violated
    );
    for target_id in [
        "RS-TARGET-MATCHES",
        "GO-TARGET-MATCHES",
        "TS-TARGET-MATCHES",
        "PY-TARGET-MATCHES",
    ] {
        assert_eq!(
            status(target_id),
            &ObligationStatus::Violated,
            "{target_id}: {:?}",
            status(target_id)
        );
    }
}
