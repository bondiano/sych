//! Regression tests for Round 3 spec review findings:
//! - `forbidden_edges` catching production -> test/stories/spec/e2e/bench edges and `e2e`/`spec`
//!   endpoint patterns.
//! - `eval_forbid_edge` downgrading `SUPPORTED` to `UNKNOWN` (`SCIP_INDEX_PARTIAL`) on unseen
//!   syntax gaps (`CFG_INACTIVE`, `MACRO_UNEXPANDED`, `DYNAMIC_UNRESOLVED`).
//! - `require_companion` allowlisting only TS-extracted shapes and `typescript` registry entries
//!   (reporting `UNKNOWN` rather than `VIOLATED` when `required_effects` is unextracted in TS/JS)
//!   and treating Python module-level `UNRESOLVED_IMPORT` as `UNKNOWN` rather than `VIOLATED`.

use std::collections::BTreeSet;

use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::{rule_checks, syntax};
use sych_core::architecture::{
    File, FileId, Item, ItemId, ItemKind, Model, NodeKind, Reference, Tree, forbidden_edges,
};
use sych_core::config::{EffectiveConfig, PolicyFiles, PolicyInput, ServerInput};
use sych_core::effects::{bindings, ledger};
use sych_core::rule_checks::{RuleChecksInput, ScipProject, evaluate_rule_checks};
use sych_core::{
    BackendStatus, DEFAULT_ATTENTION_THRESHOLD, ExecutionOutcome, Language, ObligationStatus,
    ReduceInput, Reduced, ReviewLanguage, RunFacts, Timestamp, plan, reduce,
};

use super::{common, run_rule_checks};

fn evaluate_with_effects(snap: &LocalSnapshot, rules_yaml: &str, effects_yaml: &str) -> Reduced {
    let mut files = PolicyFiles::default();
    files.files.insert(
        ".sych/config.yaml".parse().expect("path"),
        b"schema_version: 1\nreview:\n  profiles: [project_rules]\n".to_vec(),
    );
    files.files.insert(
        ".sych/rules.yaml".parse().expect("path"),
        rules_yaml.as_bytes().to_vec(),
    );
    if !effects_yaml.is_empty() {
        files.files.insert(
            ".sych/effects.yaml".parse().expect("path"),
            effects_yaml.as_bytes().to_vec(),
        );
    }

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
fn forbidden_edges_catches_prod_to_test_or_stories_and_e2e_or_spec_callers() {
    let mut tree = Tree::new();
    let pkg = tree.child(tree.root(), NodeKind::Package, "web");
    let app_mod = tree.child(pkg, NodeKind::Module, "app");
    let stories_mod = tree.child(pkg, NodeKind::Module, "stories");
    let e2e_mod = tree.child(pkg, NodeKind::Module, "e2e");
    let internal_mod = tree.child(pkg, NodeKind::Module, "internal");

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
                path: "src/app.tsx".into(),
                module: app_mod,
                test: false,
                lines: 5,
            },
            File {
                path: "src/Button.stories.tsx".into(),
                module: stories_mod,
                test: true,
                lines: 5,
            },
            File {
                path: "e2e/checkout.spec.ts".into(),
                module: e2e_mod,
                test: true,
                lines: 5,
            },
            File {
                path: "src/internal/db.ts".into(),
                module: internal_mod,
                test: false,
                lines: 5,
            },
        ],
        items: vec![
            fn_item("App", app_mod, 0),
            fn_item("PrimaryStory", stories_mod, 1),
            fn_item("runE2e", e2e_mod, 2),
            fn_item("rawDb", internal_mod, 3),
        ],
        references: vec![
            // Production src/app.tsx importing Storybook story (test = true).
            Reference {
                file: FileId::new(0),
                line: 2,
                from: app_mod,
                holder: Some(ItemId::new(0)),
                item: ItemId::new(1),
                copies: false,
                test: false,
            },
            // E2E spec importing internal DB directly.
            Reference {
                file: FileId::new(2),
                line: 3,
                from: e2e_mod,
                holder: Some(ItemId::new(2)),
                item: ItemId::new(3),
                copies: false,
                test: false,
            },
        ],
        ..Model::default()
    };

    let prod_to_stories = forbidden_edges(
        &model,
        &["src/**".into()],
        &["**/*.stories.*".into(), "tests/**".into()],
    );
    assert_eq!(prod_to_stories.len(), 1, "{prod_to_stories:?}");
    assert_eq!(prod_to_stories[0].path, "src/app.tsx");

    let e2e_to_internal = forbidden_edges(&model, &["e2e/**".into()], &["src/internal/**".into()]);
    assert_eq!(e2e_to_internal.len(), 1, "{e2e_to_internal:?}");
    assert_eq!(e2e_to_internal[0].path, "e2e/checkout.spec.ts");
}

#[test]
fn forbid_edge_reports_unknown_on_inactive_cfg_unexpanded_macro_or_dynamic_import() {
    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(
        repo.path(),
        &[
            ("src/app.rs", "pub fn run() {}\n"),
            ("app/loader.py", "def load():\n    return None\n"),
        ],
        "base",
    );
    common::repo::commit(
        repo.path(),
        &[
            (
                "src/app.rs",
                "#[cfg(feature = \"hidden_edge\")]\npub fn secret_bridge() {\n    mystery_route!();\n}\n",
            ),
            (
                "app/loader.py",
                "import importlib\n\ndef load(name: str):\n    return importlib.import_module(name)\n",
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
  - id: RUST-EDGE-CFG
    version: 1
    title: App must not depend on infra
    kind: invariant
    required: true
    severity_on_violation: high
    owner: arch
    statement: src/app.rs must not depend on src/infra.rs.
    applies_to: { paths: ["src/**"] }
    check: { kind: forbid_edge, from: ["src/app.rs"], to: ["src/infra.rs"] }
  - id: PY-EDGE-DYN
    version: 1
    title: Loader must not depend on db
    kind: invariant
    required: true
    severity_on_violation: high
    owner: arch
    statement: app/loader.py must not depend on app/db.py.
    applies_to: { paths: ["app/**"] }
    check: { kind: forbid_edge, from: ["app/loader.py"], to: ["app/db.py"] }
"#;
    let (_, _, reduced) = run_rule_checks(
        &snap,
        rules_yaml,
        vec![
            ScipProject {
                language: Language::Rust,
                project: String::new(),
                status: BackendStatus::Ready,
                limitations: Vec::new(),
                model: Some(Model::default()),
                indexed_paths: ["src/app.rs".to_owned()]
                    .into_iter()
                    .collect::<BTreeSet<_>>(),
                unparsed: Vec::new(),
                unresolved: 0,
                unknowns: Vec::new(),
                symbol_uses: Vec::new(),
                local_positions: BTreeSet::new(),
                unresolved_calls: Vec::new(),
            },
            ScipProject {
                language: Language::Python,
                project: String::new(),
                status: BackendStatus::Ready,
                limitations: Vec::new(),
                model: Some(Model::default()),
                indexed_paths: ["app/loader.py".to_owned()]
                    .into_iter()
                    .collect::<BTreeSet<_>>(),
                unparsed: Vec::new(),
                unresolved: 0,
                unknowns: Vec::new(),
                symbol_uses: Vec::new(),
                local_positions: BTreeSet::new(),
                unresolved_calls: Vec::new(),
            },
        ],
    );
    for id in ["RUST-EDGE-CFG", "PY-EDGE-DYN"] {
        let ob = reduced
            .obligations
            .iter()
            .find(|o| o.obligation.rule_id == id)
            .expect(id);
        assert!(
            matches!(
                &ob.obligation.status,
                ObligationStatus::Unknown { reason_code, .. } if reason_code == "SCIP_INDEX_PARTIAL"
            ),
            "{id} expected UNKNOWN(SCIP_INDEX_PARTIAL), got {:?}",
            ob.obligation.status
        );
    }
}

fn ts_companion_snapshot() -> (tempfile::TempDir, LocalSnapshot) {
    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(
        repo.path(),
        &[
            ("web/plain.ts", "export function load(): void {}\n"),
            (
                "web/form.tsx",
                "export function SaveForm() { return null; }\n",
            ),
        ],
        "base",
    );
    common::repo::commit(
        repo.path(),
        &[
            (
                "web/plain.ts",
                "export function load(): void {\n  void fetch('/orders');\n}\n",
            ),
            (
                "web/form.tsx",
                "export function SaveForm() {\n  const m = useMutation({ mutationFn: () => OrderApi.save() });\n  return null;\n}\n",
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
    (repo, snap)
}

#[test]
fn require_companion_enforces_ts_allowlist_honestly() {
    let (_repo, snap) = ts_companion_snapshot();

    let effects_yaml = "schema_version: 1\neffects:\n  - id: orders.insert\n    match: { language: go, symbol: Store.InsertOrder }\n    effect_kind: db_write\n  - id: ts.save\n    match: { language: typescript, symbol: OrderApi.save }\n    effect_kind: network\n";
    let rules_yaml = r#"
schema_version: 1
rules:
  - id: TS-FETCH-TRIGGER
    version: 1
    title: Unextracted TS fetch trigger
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: fe
    statement: fetch requires invalidation.
    applies_to: { paths: ["web/plain.ts"] }
    check: { kind: effect, rule: { kind: require_companion, trigger_effects: ["fetch"], required_effects: ["invalidateQueries"] } }
  - id: TS-GO-BINDING-TRIGGER
    version: 1
    title: Non-TS registry binding on TS file
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: fe
    statement: Go binding is not extracted on TS files.
    applies_to: { paths: ["web/plain.ts"] }
    check: { kind: effect, rule: { kind: require_companion, trigger_effects: ["orders.insert"], required_effects: ["invalidateQueries"] } }
  - id: TS-UNEXTRACTED-COMPANION
    version: 1
    title: Extracted TS trigger with unextracted companion
    kind: invariant
    required: true
    severity_on_violation: high
    owner: fe
    statement: useMutation requires event emission.
    applies_to: { paths: ["web/form.tsx"] }
    check: { kind: effect, rule: { kind: require_companion, trigger_effects: ["useMutation"], required_effects: ["event"] } }
  - id: TS-EXTRACTED-BOTH
    version: 1
    title: Extracted TS wrapper without extracted companion
    kind: invariant
    required: true
    severity_on_violation: high
    owner: fe
    statement: OrderApi.save requires invalidateQueries.
    applies_to: { paths: ["web/form.tsx"] }
    check: { kind: effect, rule: { kind: require_companion, trigger_effects: ["ts.save"], required_effects: ["invalidateQueries"] } }
"#;
    let reduced = evaluate_with_effects(&snap, rules_yaml, effects_yaml);
    let status_of = |id: &str| {
        &reduced
            .obligations
            .iter()
            .find(|o| o.obligation.rule_id == id)
            .expect(id)
            .obligation
            .status
    };
    for id in [
        "TS-FETCH-TRIGGER",
        "TS-GO-BINDING-TRIGGER",
        "TS-UNEXTRACTED-COMPANION",
    ] {
        assert!(
            matches!(
                status_of(id),
                ObligationStatus::Unknown { reason_code, .. } if reason_code == "EFFECT_LEDGER_INCOMPLETE"
            ),
            "{id} expected UNKNOWN(EFFECT_LEDGER_INCOMPLETE), got {:?}",
            status_of(id)
        );
    }
    assert_eq!(status_of("TS-EXTRACTED-BOTH"), &ObligationStatus::Violated);
}

#[test]
fn require_companion_treats_python_unresolved_imports_as_unknown() {
    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(
        repo.path(),
        &[(
            "app/orders.py",
            "def create_order(conn):\n    return None\n",
        )],
        "base",
    );
    common::repo::commit(
        repo.path(),
        &[(
            "app/orders.py",
            "import external_audit\n\ndef create_order(conn):\n    conn.execute('INSERT INTO orders VALUES (1)')\n    external_audit.emit('order.created')\n",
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

    let rules_yaml = r#"
schema_version: 1
rules:
  - id: PY-UNRESOLVED-COMPANION
    version: 1
    title: Python unresolved third-party import prevents false VIOLATED
    kind: invariant
    required: true
    severity_on_violation: high
    owner: app
    statement: DB writes require audit emission.
    applies_to: { paths: ["app/orders.py"] }
    check:
      kind: effect
      rule: { kind: require_companion, trigger_effects: ["db_write"], required_effects: ["audit.emit"] }
"#;
    let reduced = evaluate_with_effects(&snap, rules_yaml, "");
    assert!(
        matches!(
            &reduced.obligations[0].obligation.status,
            ObligationStatus::Unknown { reason_code, .. } if reason_code == "EFFECT_UNRESOLVED"
        ),
        "{:?}",
        reduced.obligations[0].obligation.status
    );
}
