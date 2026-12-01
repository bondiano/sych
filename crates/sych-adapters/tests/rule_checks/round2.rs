//! Regression tests for Round 2 spec review findings:
//! - Effect check three-valued `UNKNOWN` (`EFFECT_UNRESOLVED`) for Rust, unsupported TS shapes,
//!   Go `InterfaceCall`, Python `RuntimeRegistration`, and unresolved imports.
//! - TypeScript `lib.<target>.d.ts` / `fs.promises.d.ts` SCIP candidate stripping.
//! - Rust statement-position macros (`println!`, `std::println!`) and nested expressions in macro
//!   token streams, plus `rust-analyzer` internal macro modules (`std::macros::println!`).
//! - Intra-crate `crate::...` edge selectors in multi-package Cargo workspace models.

use std::collections::BTreeSet;

use sych_adapters::architecture::scip_symbol_candidates;
use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::{rule_checks, syntax};
use sych_core::architecture::{
    File, FileId, Item, ItemId, ItemKind, Model, NodeKind, Reference, Tree,
};
use sych_core::config::{EffectiveConfig, PolicyFiles, PolicyInput, ServerInput};
use sych_core::effects::{bindings, ledger};
use sych_core::rule_checks::{RuleChecksInput, ScipProject, SymbolUse, evaluate_rule_checks};
use sych_core::{
    BackendStatus, DEFAULT_ATTENTION_THRESHOLD, ExecutionOutcome, Language, ObligationStatus,
    ReduceInput, Reduced, ReviewLanguage, RunFacts, Timestamp, plan, reduce,
};

use super::{common, run_rule_checks};

fn evaluate_full_effects(snap: &LocalSnapshot, rules_yaml: &str) -> Reduced {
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
    .expect("effective");
    let syn = syntax::collect(snap, &effective.repository.effects);
    let reg = bindings(&effective.repository.effects, &snap.manifest);
    let eff_ledger = ledger(&snap.snapshot.id, &snap.manifest, &syn, &[], reg);
    let facts = RunFacts {
        syntax: syn,
        ledger: eff_ledger,
        ..RunFacts::default()
    };
    let review_plan = plan(
        &snap.snapshot.id,
        &snap.manifest,
        &effective.repository,
        &facts,
    );
    let check_facts = rule_checks::collect(snap, &effective.repository.rules, Vec::new());
    let out = evaluate_rule_checks(&RuleChecksInput {
        snapshot: &snap.snapshot,
        manifest: &snap.manifest,
        plan: &review_plan,
        facts: &facts,
        check_facts: &check_facts,
        reader: snap,
        language: ReviewLanguage::En,
        now: Timestamp::UNIX_EPOCH,
    });
    reduce(&ReduceInput {
        plan: &review_plan,
        assessments: &out.assessments,
        evidence: &out.evidence,
        findings: &out.findings,
        candidates: &[],
        task_gaps: &[],
        questions: &out.questions,
        outcome: ExecutionOutcome::PlanExecuted,
        attention_threshold: DEFAULT_ATTENTION_THRESHOLD,
        now: Timestamp::UNIX_EPOCH,
        block_on: &[],
    })
}

#[test]
fn effect_checks_stay_unknown_for_rust_ts_and_unresolved_or_interface_syntax() {
    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(
        repo.path(),
        &[
            ("src/worker.rs", "pub fn run() {}\n"),
            ("web/job.ts", "export function run(): void {}\n"),
            (
                "pkg/svc.go",
                "package pkg\ntype Store interface { Audit() error }\n",
            ),
            ("app/plugin.py", "def load(reg):\n    return None\n"),
        ],
        "base",
    );
    common::repo::commit(
        repo.path(),
        &[
            (
                "src/worker.rs",
                "pub fn run() {\n    std::thread::spawn(|| {\n        let _ = std::fs::write(\"out\", \"x\");\n    });\n}\n",
            ),
            (
                "web/job.ts",
                "export function run(): void {\n  setTimeout(() => { void fetch('/api'); }, 0);\n}\n",
            ),
            (
                "pkg/svc.go",
                "package pkg\ntype Store interface { Audit() error }\nfunc Save(s Store) error {\n\treturn s.Audit()\n}\n",
            ),
            (
                "app/plugin.py",
                "import external_untracked_pkg\n\ndef load(reg):\n    reg.register('hook', external_untracked_pkg.run)\n",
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
    .expect("snap");

    let rules_yaml = r#"
schema_version: 1
rules:
  - id: RUST-DETACHED
    version: 1
    title: No detached filesystem writes in Rust
    kind: invariant
    required: true
    severity_on_violation: high
    owner: arch
    statement: Rust code must not spawn detached writes.
    applies_to: { paths: ["src/**"] }
    check: { kind: effect, rule: { kind: forbid_detached, kinds: [filesystem] } }
  - id: TS-DETACHED
    version: 1
    title: No detached network calls in TS
    kind: invariant
    required: true
    severity_on_violation: high
    owner: arch
    statement: TypeScript code must not spawn detached network calls.
    applies_to: { paths: ["web/**"] }
    check: { kind: effect, rule: { kind: forbid_detached, kinds: [network] } }
  - id: TS-TX
    version: 1
    title: Require transaction on TS db writes
    kind: invariant
    required: true
    severity_on_violation: high
    owner: db
    statement: TypeScript DB writes require a transaction.
    applies_to: { paths: ["web/**"] }
    check: { kind: effect, rule: { kind: require_transaction, kinds: [db_write] } }
  - id: TS-COMPANION-DB
    version: 1
    title: Require companion on TS db writes
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: db
    statement: TypeScript DB writes require network audit.
    applies_to: { paths: ["web/**"] }
    check:
      kind: effect
      rule: { kind: require_companion, trigger_effects: ["db_write"], required_effects: ["network"] }
  - id: GO-IFACE
    version: 1
    title: Go interface call stays honest
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: arch
    statement: Detached DB writes are forbidden in Go.
    applies_to: { paths: ["pkg/**"] }
    check: { kind: effect, rule: { kind: forbid_detached, kinds: [db_write] } }
  - id: PY-UNRESOLVED
    version: 1
    title: Python unresolved import and runtime registration stay honest
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: arch
    statement: Detached DB writes are forbidden in Python.
    applies_to: { paths: ["app/**"] }
    check: { kind: effect, rule: { kind: forbid_detached, kinds: [db_write] } }
"#;
    let reduced = evaluate_full_effects(&snap, rules_yaml);
    for (id, expected_code) in [
        ("RUST-DETACHED", "EFFECT_LEDGER_INCOMPLETE"),
        ("TS-DETACHED", "EFFECT_LEDGER_INCOMPLETE"),
        ("TS-TX", "EFFECT_LEDGER_INCOMPLETE"),
        ("TS-COMPANION-DB", "EFFECT_LEDGER_INCOMPLETE"),
        ("GO-IFACE", "EFFECT_UNRESOLVED"),
        ("PY-UNRESOLVED", "EFFECT_UNRESOLVED"),
    ] {
        let ob = reduced
            .obligations
            .iter()
            .find(|o| o.obligation.rule_id == id)
            .expect(id);
        assert!(
            matches!(
                &ob.obligation.status,
                ObligationStatus::Unknown { reason_code, .. } if reason_code == expected_code
            ),
            "{id} expected UNKNOWN({expected_code}), got {:?}",
            ob.obligation.status
        );
    }
}

#[test]
fn ts_dts_globals_and_rust_macros_match_in_scip_and_ast() {
    let eval_cands = scip_symbol_candidates(
        Language::Typescript,
        "scip-typescript npm typescript 5.0.0 `lib.es5.d.ts`/eval().",
    );
    assert!(eval_cands.contains(&"eval".to_owned()), "{eval_cands:?}");

    let fs_prom = scip_symbol_candidates(
        Language::Typescript,
        "scip-typescript npm @types/node 20.0.0 `fs.promises.d.ts`/writeFile().",
    );
    assert!(
        fs_prom.contains(&"fs.promises.writeFile".to_owned())
            && fs_prom.contains(&"node:fs.promises.writeFile".to_owned()),
        "{fs_prom:?}"
    );

    let println_cands = scip_symbol_candidates(
        Language::Rust,
        "rust-analyzer cargo std 1.80.0 macros/println!",
    );
    assert!(
        println_cands.contains(&"println!".to_owned())
            && println_cands.contains(&"std::println!".to_owned())
            && println_cands.contains(&"println".to_owned())
            && println_cands.contains(&"std::println".to_owned()),
        "{println_cands:?}"
    );

    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(
        repo.path(),
        &[
            ("src/lib.rs", "pub fn f() {}\n"),
            ("web/eval.ts", "export const x = 1;\n"),
        ],
        "base",
    );
    common::repo::commit(
        repo.path(),
        &[
            (
                "src/lib.rs",
                "pub fn f() {\n    println!(\"secret\");\n    println!(\"{}\", std::env::var(\"SECRET\").unwrap_or_default());\n}\n",
            ),
            ("web/eval.ts", "export const f = eval;\n"),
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
    .expect("snap");

    let rules_yaml = r#"
schema_version: 1
rules:
  - id: NO-PRINTLN
    version: 1
    title: No println! in library code
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: eng
    statement: Library code must not call println!.
    applies_to: { paths: ["src/**"] }
    check: { kind: forbid_symbol, languages: [rust], symbols: ["std::println!"] }
  - id: NO-ENV-IN-MACRO
    version: 1
    title: No env::var inside macro arguments
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Library code must not read env::var inside macros.
    applies_to: { paths: ["src/**"] }
    check: { kind: forbid_symbol, languages: [rust], symbols: ["std::env::var"] }
  - id: NO-INDIRECT-EVAL
    version: 1
    title: No eval reference in TypeScript
    kind: invariant
    required: true
    severity_on_violation: critical
    owner: sec
    statement: TypeScript code must not reference eval.
    applies_to: { paths: ["web/**"] }
    check: { kind: forbid_symbol, languages: [typescript], symbols: ["eval"] }
"#;
    let (_, _, reduced) = run_rule_checks(
        &snap,
        rules_yaml,
        vec![ScipProject {
            language: Language::Typescript,
            project: String::new(),
            status: BackendStatus::Ready,
            limitations: Vec::new(),
            model: Some(Model::default()),
            indexed_paths: ["web/eval.ts".to_owned()].into_iter().collect(),
            unparsed: Vec::new(),
            unresolved: 0,
            unknowns: Vec::new(),
            symbol_uses: vec![SymbolUse {
                path: "web/eval.ts".parse().expect("path"),
                line: 1,
                col: None,
                in_changed_construct: true,
                candidates: eval_cands,
            }],
            local_positions: BTreeSet::new(),
            unresolved_calls: Vec::new(),
        }],
    );
    for id in ["NO-PRINTLN", "NO-ENV-IN-MACRO", "NO-INDIRECT-EVAL"] {
        let ob = reduced
            .obligations
            .iter()
            .find(|o| o.obligation.rule_id == id)
            .expect(id);
        assert_eq!(ob.obligation.status, ObligationStatus::Violated, "{id}");
    }
}

#[test]
fn forbid_edge_crate_selector_does_not_fire_across_different_workspace_crates() {
    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(
        repo.path(),
        &[
            ("crates/sych-core/src/api.rs", "pub fn c_api() {}\n"),
            ("crates/sych-core/src/broker.rs", "pub fn c_brk() {}\n"),
            ("crates/sych-app/src/api.rs", "pub fn a_api() {}\n"),
        ],
        "base",
    );
    common::repo::commit(
        repo.path(),
        &[(
            "crates/sych-core/src/broker.rs",
            "pub fn c_brk() {\n    let _ = 1;\n}\n",
        )],
        "head",
    );
    let snap = LocalSnapshot::capture(&SnapshotRequest {
        repo: repo.path(),
        base: "HEAD~1",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snap");

    let mut tree = Tree::new();
    let pkg_core = tree.child(tree.root(), NodeKind::Package, "sych-core");
    let core_api = tree.child(pkg_core, NodeKind::Module, "api");
    let core_brk = tree.child(pkg_core, NodeKind::Module, "broker");
    let pkg_app = tree.child(tree.root(), NodeKind::Package, "sych-app");
    let app_api = tree.child(pkg_app, NodeKind::Module, "api");

    let fn_item = |name: &str, owner, file_idx| Item {
        name: name.into(),
        owner,
        module: None,
        file: Some(FileId::new(file_idx)),
        kind: ItemKind::Function,
        parent: None,
        trait_impl: false,
        takes_self: false,
        holds_nothing: false,
    };
    let model = Model {
        tree,
        files: vec![
            File {
                path: "crates/sych-core/src/api.rs".into(),
                module: core_api,
                test: false,
                lines: 1,
            },
            File {
                path: "crates/sych-core/src/broker.rs".into(),
                module: core_brk,
                test: false,
                lines: 3,
            },
            File {
                path: "crates/sych-app/src/api.rs".into(),
                module: app_api,
                test: false,
                lines: 1,
            },
        ],
        items: vec![
            fn_item("c_api", core_api, 0),
            fn_item("c_brk", core_brk, 1),
            fn_item("a_api", app_api, 2),
        ],
        // Untouched sych-app::api calls modified sych-core::broker (cross-crate, NOT intra-crate!).
        references: vec![Reference {
            file: FileId::new(2),
            line: 1,
            from: app_api,
            holder: Some(ItemId::new(2)),
            item: ItemId::new(1),
            copies: false,
            test: false,
        }],
        ..Model::default()
    };

    let rules_yaml = r#"
schema_version: 1
rules:
  - id: CORE-API-NO-BROKER
    version: 1
    title: Intra-crate api must not depend on broker
    kind: invariant
    required: true
    severity_on_violation: high
    owner: arch
    statement: Within sych-core, api must not depend on broker.
    applies_to: { paths: ["crates/sych-core/**"] }
    check:
      kind: forbid_edge
      from: ["crate::api"]
      to: ["crate::broker"]
"#;
    let (_, _, reduced) = run_rule_checks(
        &snap,
        rules_yaml,
        vec![ScipProject {
            language: Language::Rust,
            project: String::new(),
            status: BackendStatus::Ready,
            limitations: Vec::new(),
            model: Some(model),
            indexed_paths: [
                "crates/sych-core/src/api.rs",
                "crates/sych-core/src/broker.rs",
                "crates/sych-app/src/api.rs",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>(),
            unparsed: Vec::new(),
            unresolved: 0,
            unknowns: Vec::new(),
            symbol_uses: Vec::new(),
            local_positions: BTreeSet::new(),
            unresolved_calls: Vec::new(),
        }],
    );
    assert_eq!(
        reduced.obligations[0].obligation.status,
        ObligationStatus::Supported
    );
}
