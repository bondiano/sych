//! Regression tests for Round 5 Spec Review fixes:
//! 1. `SyntaxKind::TxBoundary` skipped in `eval_require_transaction` and excluded from generic
//!    `db_write` triggers/companions unless explicitly targeted by `tx:*` / `db_write:tx:*`.
//! 2. `eval_require_transaction` and `eval_forbid_detached` evaluating `HEAD` `SyntaxFacts` when
//!    `EffectLedger` prunes unchanged `Preserved` effects.
//! 3. File-level unseen syntax gaps (`InactiveCfg`, `UnexpandedMacro`, `DynamicDispatch`,
//!    `MonkeyPatch`, `RuntimeRegistration`, `InterfaceCall`) without `f.in_change` filtering on
//!    `forbid_edge` / `effect`, and construct-scoped unseen syntax gaps on `forbid_symbol`.

use std::path::Path;

use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::rule_checks;
use sych_core::rule_checks::ScipProject;
use sych_core::{Language, ObligationStatus, Reduced};

use super::round4::{encode_scip_index, occ};
use super::round4_effects::run_effects_full;
use super::{common, run_rule_checks};

fn run_effects(snap: &LocalSnapshot, rules_yaml: &str) -> Reduced {
    run_effects_full(snap, rules_yaml, "")
}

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

#[test]
fn tx_boundary_skipped_in_require_transaction_and_generic_companion_triggers() {
    let (_repo, snap) = make_snap(
        &[
            ("pkg/tx.go", "package pkg\n"),
            ("pkg/helper.go", "package pkg\n"),
        ],
        &[
            (
                "pkg/tx.go",
                "package pkg\nimport (\n\t\"context\"\n\t\"database/sql\"\n)\nfunc SaveOrder(ctx context.Context, db *sql.DB) error {\n\ttx, err := db.BeginTx(ctx, nil)\n\tif err != nil { return err }\n\tif _, err := tx.ExecContext(ctx, \"INSERT INTO orders VALUES (1)\"); err != nil {\n\t\t_ = tx.Rollback()\n\t\treturn err\n\t}\n\treturn tx.Commit()\n}\n",
            ),
            (
                "pkg/helper.go",
                "package pkg\nimport (\n\t\"context\"\n\t\"database/sql\"\n)\nfunc OpenTx(ctx context.Context, db *sql.DB) (*sql.Tx, error) {\n\treturn db.BeginTx(ctx, nil)\n}\nfunc AbortTx(tx *sql.Tx) {\n\t_ = tx.Rollback()\n}\n",
            ),
        ],
    );

    let rules_yaml = r#"
schema_version: 1
rules:
  - id: TX-KIND-DB-WRITE
    version: 1
    title: Go DB writes require transaction
    kind: invariant
    required: true
    severity_on_violation: high
    owner: db
    statement: All DB writes run inside a transaction.
    applies_to: { paths: ["pkg/**"] }
    check: { kind: effect, rule: { kind: require_transaction, kinds: [db_write] } }
  - id: TX-PATTERN-DB-WRITE
    version: 1
    title: Go db_write:* requires transaction
    kind: invariant
    required: true
    severity_on_violation: high
    owner: db
    statement: All db_write:* calls run inside a transaction.
    applies_to: { paths: ["pkg/**"] }
    check: { kind: effect, rule: { kind: require_transaction, effects: ["db_write:*"] } }
  - id: COMPANION-GENERIC-DB-WRITE
    version: 1
    title: Tx helper does not trigger generic db_write companion
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: db
    statement: Generic db_write triggers require http.Post, ignoring TxBoundary helpers.
    applies_to: { paths: ["pkg/helper.go"] }
    check: { kind: effect, rule: { kind: require_companion, trigger_effects: ["db_write"], required_effects: ["http.Post"] } }
  - id: COMPANION-EXPLICIT-TX-TRIGGER
    version: 1
    title: Explicit tx:BeginTx trigger still matches
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: db
    statement: Explicit tx:BeginTx trigger requires http.Post.
    applies_to: { paths: ["pkg/helper.go"] }
    check: { kind: effect, rule: { kind: require_companion, trigger_effects: ["tx:BeginTx"], required_effects: ["http.Post"] } }
  - id: COMPANION-EXPLICIT-TX-REQUIRED
    version: 1
    title: Explicit tx:Commit companion matches SaveOrder
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: db
    statement: ExecContext requires tx:Commit in same function.
    applies_to: { paths: ["pkg/tx.go"] }
    check: { kind: effect, rule: { kind: require_companion, trigger_effects: ["ExecContext"], required_effects: ["tx:Commit"] } }
"#;

    let reduced = run_effects(&snap, rules_yaml);
    let status = |id: &str| {
        &reduced
            .obligations
            .iter()
            .find(|o| o.obligation.rule_id == id)
            .expect(id)
            .obligation
            .status
    };
    assert_eq!(status("TX-KIND-DB-WRITE"), &ObligationStatus::Supported);
    assert_eq!(status("TX-PATTERN-DB-WRITE"), &ObligationStatus::Supported);
    assert_eq!(
        status("COMPANION-GENERIC-DB-WRITE"),
        &ObligationStatus::Supported
    );
    assert_eq!(
        status("COMPANION-EXPLICIT-TX-TRIGGER"),
        &ObligationStatus::Violated
    );
    assert_eq!(
        status("COMPANION-EXPLICIT-TX-REQUIRED"),
        &ObligationStatus::Supported
    );
}

const PRESERVED_EFFECT_RULES: &str = r#"
schema_version: 1
rules:
  - id: PY-PRESERVED-BARE
    version: 1
    title: Python preserved bare DbCall stays UNKNOWN
    kind: invariant
    required: true
    severity_on_violation: high
    owner: db
    statement: Python DB writes require a transaction.
    applies_to: { paths: ["app/orders.py"] }
    check: { kind: effect, rule: { kind: require_transaction, kinds: [db_write] } }
  - id: PY-PRESERVED-ATOMIC
    version: 1
    title: Python preserved atomic DbCall with Partial resolution stays UNKNOWN
    kind: invariant
    required: true
    severity_on_violation: high
    owner: db
    statement: Python DB writes require a transaction.
    applies_to: { paths: ["app/atomic_orders.py"] }
    check: { kind: effect, rule: { kind: require_transaction, kinds: [db_write] } }
  - id: GO-PRESERVED-NON-TX
    version: 1
    title: Go preserved non-tx DbCall is VIOLATED
    kind: invariant
    required: true
    severity_on_violation: high
    owner: db
    statement: Go DB writes require a transaction.
    applies_to: { paths: ["pkg/raw.go"] }
    check: { kind: effect, rule: { kind: require_transaction, kinds: [db_write] } }
  - id: GO-PRESERVED-DETACHED
    version: 1
    title: Go preserved detached WriteFile is VIOLATED
    kind: invariant
    required: true
    severity_on_violation: high
    owner: arch
    statement: Go must not spawn detached writes.
    applies_to: { paths: ["pkg/bg.go"] }
    check: { kind: effect, rule: { kind: forbid_detached, kinds: [filesystem] } }
"#;

#[test]
fn pruned_preserved_effects_evaluated_from_head_syntax_facts() {
    let (_repo, snap) = make_snap(
        &[
            (
                "app/orders.py",
                "def save_bare(cursor):\n    cursor.execute('INSERT INTO t VALUES (1)')\n    return 1\n",
            ),
            (
                "app/atomic_orders.py",
                "def save_atomic(transaction, cursor):\n    with transaction.atomic():\n        cursor.execute('INSERT INTO t VALUES (1)')\n    return 1\n",
            ),
            (
                "pkg/raw.go",
                "package pkg\nimport (\n\t\"context\"\n\t\"database/sql\"\n)\nfunc RawWrite(ctx context.Context, db *sql.DB) int {\n\t_, _ = db.ExecContext(ctx, \"INSERT INTO t VALUES (1)\")\n\treturn 1\n}\n",
            ),
            (
                "pkg/bg.go",
                "package pkg\nimport \"os\"\nfunc SpawnWrite() int {\n\tgo func() { _ = os.WriteFile(\"out\", nil, 0600) }()\n\treturn 1\n}\n",
            ),
        ],
        &[
            (
                "app/orders.py",
                "def save_bare(cursor):\n    cursor.execute('INSERT INTO t VALUES (1)')\n    return 2\n",
            ),
            (
                "app/atomic_orders.py",
                "def save_atomic(transaction, cursor):\n    with transaction.atomic():\n        cursor.execute('INSERT INTO t VALUES (1)')\n    return 2\n",
            ),
            (
                "pkg/raw.go",
                "package pkg\nimport (\n\t\"context\"\n\t\"database/sql\"\n)\nfunc RawWrite(ctx context.Context, db *sql.DB) int {\n\t_, _ = db.ExecContext(ctx, \"INSERT INTO t VALUES (1)\")\n\treturn 2\n}\n",
            ),
            (
                "pkg/bg.go",
                "package pkg\nimport \"os\"\nfunc SpawnWrite() int {\n\tgo func() { _ = os.WriteFile(\"out\", nil, 0600) }()\n\treturn 2\n}\n",
            ),
        ],
    );

    let reduced = run_effects(&snap, PRESERVED_EFFECT_RULES);
    let status = |id: &str| {
        &reduced
            .obligations
            .iter()
            .find(|o| o.obligation.rule_id == id)
            .expect(id)
            .obligation
            .status
    };
    for id in ["PY-PRESERVED-BARE", "PY-PRESERVED-ATOMIC"] {
        assert!(
            matches!(
                status(id),
                ObligationStatus::Unknown { reason_code, .. } if reason_code == "EFFECT_UNRESOLVED"
            ),
            "{id}: {:?}",
            status(id)
        );
    }
    assert_eq!(status("GO-PRESERVED-NON-TX"), &ObligationStatus::Violated);
    assert_eq!(status("GO-PRESERVED-DETACHED"), &ObligationStatus::Violated);
}

#[test]
fn unchanged_unseen_gaps_caught_in_file_level_forbid_edge_and_effect() {
    let (repo, snap) = make_snap(
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n",
            ),
            (
                "src/lib.rs",
                "#[cfg(feature = \"rare\")]\nuse crate::infra::secret;\npub mod infra;\npub fn run() -> usize {\n    mystery_route!();\n    1\n}\n",
            ),
            ("src/infra.rs", "pub fn secret() {}\n"),
            (
                "pkg/iface.go",
                "package pkg\ntype Store interface { Save() }\nfunc Call(s Store) int {\n\ts.Save()\n\treturn 1\n}\n",
            ),
            (
                "fx/dyn_edge.py",
                "import importlib\ndef load(name):\n    importlib.import_module(name)\n    return 1\n",
            ),
        ],
        &[
            (
                "src/lib.rs",
                "#[cfg(feature = \"rare\")]\nuse crate::infra::secret;\npub mod infra;\npub fn run() -> usize {\n    mystery_route!();\n    2\n}\n",
            ),
            (
                "pkg/iface.go",
                "package pkg\ntype Store interface { Save() }\nfunc Call(s Store) int {\n\ts.Save()\n\treturn 2\n}\n",
            ),
            (
                "fx/dyn_edge.py",
                "import importlib\ndef load(name):\n    importlib.import_module(name)\n    return 2\n",
            ),
        ],
    );

    let eff_rules = "schema_version: 1\nrules:\n  - id: GO-IFACE-UNCHANGED\n    version: 1\n    title: Unchanged Go InterfaceCall keeps effect check honest\n    kind: invariant\n    required: true\n    severity_on_violation: high\n    owner: arch\n    statement: No detached DB writes.\n    applies_to: { paths: [\"pkg/iface.go\"] }\n    check: { kind: effect, rule: { kind: forbid_detached, kinds: [db_write] } }\n";
    let eff_reduced = run_effects(&snap, eff_rules);
    assert!(matches!(
        &eff_reduced.obligations[0].obligation.status,
        ObligationStatus::Unknown { reason_code, .. } if reason_code == "EFFECT_UNRESOLVED"
    ));

    let rs_idx = encode_scip_index(&[
        (
            "src/lib.rs",
            true,
            &[occ([2, 8, 13], "rust-analyzer cargo fx 0.1.0 lib/", true)],
        ),
        (
            "src/infra.rs",
            true,
            &[occ(
                [0, 7, 13],
                "rust-analyzer cargo fx 0.1.0 lib/infra/secret().",
                true,
            )],
        ),
    ]);
    let rs_proj = rule_checks::scip_project_from_built(
        &snap,
        Language::Rust,
        String::new(),
        common::architecture::built(Language::Rust, &rs_idx, repo.path()),
        Vec::new(),
    );
    let py_idx = encode_scip_index(&[(
        "fx/dyn_edge.py",
        false,
        &[occ(
            [1, 4, 8],
            "scip-python python fx 0 `fx.dyn_edge`/load().",
            true,
        )],
    )]);
    let py_proj = rule_checks::scip_project_from_built(
        &snap,
        Language::Python,
        String::new(),
        common::architecture::built(Language::Python, &py_idx, repo.path()),
        Vec::new(),
    );
    let edge_rules = "schema_version: 1\nrules:\n  - id: RS-EDGE-UNSEEN\n    version: 1\n    title: Unchanged cfg/macro keeps forbid_edge honest\n    kind: invariant\n    required: true\n    severity_on_violation: high\n    owner: arch\n    statement: Root must not depend on infra.\n    applies_to: { paths: [\"src/lib.rs\"] }\n    check: { kind: forbid_edge, from: [\"src/lib.rs\"], to: [\"src/infra.rs\"] }\n  - id: PY-EDGE-UNSEEN\n    version: 1\n    title: Unchanged import_module keeps forbid_edge honest\n    kind: invariant\n    required: true\n    severity_on_violation: high\n    owner: arch\n    statement: dyn_edge must not depend on infra.\n    applies_to: { paths: [\"fx/dyn_edge.py\"] }\n    check: { kind: forbid_edge, from: [\"fx/dyn_edge.py\"], to: [\"src/infra.rs\"] }\n";
    let (_, _, edge_res) = run_rule_checks(&snap, edge_rules, vec![rs_proj, py_proj]);
    for ob in &edge_res.obligations {
        assert!(
            matches!(
                &ob.obligation.status,
                ObligationStatus::Unknown { reason_code, .. } if reason_code == "SCIP_INDEX_PARTIAL"
            ),
            "{}: {:?}",
            ob.obligation.rule_id,
            ob.obligation.status
        );
    }
}

fn scip_projects_for_sym_repo(snap: &LocalSnapshot, root: &Path) -> Vec<ScipProject> {
    let rs_idx = encode_scip_index(&[(
        "src/sym.rs",
        true,
        &[occ(
            [0, 7, 18],
            "rust-analyzer cargo fx 0.1.0 sym/dirty_macro().",
            true,
        )],
    )]);
    let go_idx = encode_scip_index(&[(
        "pkg/sym.go",
        true,
        &[occ(
            [0, 8, 11],
            "scip-go gomod example.com/fx . `example.com/fx/pkg`/",
            true,
        )],
    )]);
    let py_idx = encode_scip_index(&[(
        "fx/sym.py",
        false,
        &[occ(
            [0, 4, 12],
            "scip-python python fx 0 `fx.sym`/with_dyn().",
            true,
        )],
    )]);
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
        rule_checks::scip_project_from_built(
            snap,
            Language::Python,
            String::new(),
            common::architecture::built(Language::Python, &py_idx, root),
            Vec::new(),
        ),
    ]
}

#[test]
fn forbid_symbol_scopes_unchanged_unseen_gaps_to_changed_constructs() {
    let base_files = [
        (
            "src/sym.rs",
            "pub fn dirty_macro() -> usize {\n    mystery!();\n    1\n}\npub fn clean() -> usize {\n    1\n}\n",
        ),
        (
            "pkg/sym.go",
            "package pkg\ntype Store interface { Delete() }\nfunc WithIface(s Store) int {\n\ts.Delete()\n\treturn 1\n}\nfunc Clean() int {\n\treturn 1\n}\n",
        ),
        (
            "fx/sym.py",
            "def with_dyn(code):\n    eval(code)\n    return 1\n\ndef clean():\n    return 1\n",
        ),
    ];
    let rules = "schema_version: 1\nrules:\n  - id: RS-SYM\n    version: 1\n    title: No env var\n    kind: invariant\n    required: true\n    severity_on_violation: high\n    owner: sec\n    statement: No std::env::var.\n    applies_to: { paths: [\"src/sym.rs\"] }\n    check: { kind: forbid_symbol, languages: [rust], symbols: [\"std::env::var\"] }\n  - id: GO-SYM\n    version: 1\n    title: No exec\n    kind: invariant\n    required: true\n    severity_on_violation: high\n    owner: sec\n    statement: No os/exec.Command.\n    applies_to: { paths: [\"pkg/sym.go\"] }\n    check: { kind: forbid_symbol, languages: [go], symbols: [\"os/exec.Command\"] }\n  - id: PY-SYM\n    version: 1\n    title: No system\n    kind: invariant\n    required: true\n    severity_on_violation: high\n    owner: sec\n    statement: No os.system.\n    applies_to: { paths: [\"fx/sym.py\"] }\n    check: { kind: forbid_symbol, languages: [python], symbols: [\"os.system\"] }\n";

    let (dirty_repo, dirty_snap) = make_snap(
        &base_files,
        &[
            (
                "src/sym.rs",
                "pub fn dirty_macro() -> usize {\n    mystery!();\n    2\n}\npub fn clean() -> usize {\n    1\n}\n",
            ),
            (
                "pkg/sym.go",
                "package pkg\ntype Store interface { Delete() }\nfunc WithIface(s Store) int {\n\ts.Delete()\n\treturn 2\n}\nfunc Clean() int {\n\treturn 1\n}\n",
            ),
            (
                "fx/sym.py",
                "def with_dyn(code):\n    eval(code)\n    return 2\n\ndef clean():\n    return 1\n",
            ),
        ],
    );
    let (_, _, dirty_res) = run_rule_checks(
        &dirty_snap,
        rules,
        scip_projects_for_sym_repo(&dirty_snap, dirty_repo.path()),
    );
    for ob in &dirty_res.obligations {
        assert!(
            matches!(
                &ob.obligation.status,
                ObligationStatus::Unknown { reason_code, .. } if reason_code == "SCIP_INDEX_PARTIAL"
            ),
            "{}: {:?}",
            ob.obligation.rule_id,
            ob.obligation.status
        );
    }

    let (clean_repo, clean_snap) = make_snap(
        &base_files,
        &[
            (
                "src/sym.rs",
                "pub fn dirty_macro() -> usize {\n    mystery!();\n    1\n}\npub fn clean() -> usize {\n    2\n}\n",
            ),
            (
                "pkg/sym.go",
                "package pkg\ntype Store interface { Delete() }\nfunc WithIface(s Store) int {\n\ts.Delete()\n\treturn 1\n}\nfunc Clean() int {\n\treturn 2\n}\n",
            ),
            (
                "fx/sym.py",
                "def with_dyn(code):\n    eval(code)\n    return 1\n\ndef clean():\n    return 2\n",
            ),
        ],
    );
    let (_, _, clean_res) = run_rule_checks(
        &clean_snap,
        rules,
        scip_projects_for_sym_repo(&clean_snap, clean_repo.path()),
    );
    for ob in &clean_res.obligations {
        assert_eq!(
            ob.obligation.status,
            ObligationStatus::Supported,
            "{}: {:?}",
            ob.obligation.rule_id,
            ob.obligation.status
        );
    }
}
