//! Regression tests for Round 4 Fix 3:
//! - `effect` three-valued honesty (`EFFECT_LEDGER_INCOMPLETE`) across Go, Python, and TypeScript,
//!   language-filtered `registry` lookup in `effects/build.rs`, and file-level `UNRESOLVED_IMPORT`
//!   surfacing regardless of `f.in_change`.

use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::{rule_checks, syntax};
use sych_core::config::{EffectiveConfig, PolicyFiles, PolicyInput, ServerInput};
use sych_core::effects::{bindings, ledger};
use sych_core::rule_checks::{RuleChecksInput, evaluate_rule_checks};
use sych_core::{
    DEFAULT_ATTENTION_THRESHOLD, ExecutionOutcome, ObligationStatus, ReduceInput, Reduced,
    ReviewLanguage, RunFacts, Timestamp, plan, reduce,
};

use super::common;

pub(super) fn run_effects_full(
    snap: &LocalSnapshot,
    rules_yaml: &str,
    effects_yaml: &str,
) -> Reduced {
    let mut pf = PolicyFiles::default();
    pf.files.insert(
        ".sych/config.yaml".parse().expect("p"),
        b"schema_version: 1\nreview:\n  profiles: [project_rules]\n".to_vec(),
    );
    pf.files
        .insert(".sych/rules.yaml".parse().expect("p"), rules_yaml.into());
    if !effects_yaml.is_empty() {
        pf.files.insert(
            ".sych/effects.yaml".parse().expect("p"),
            effects_yaml.into(),
        );
    }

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

fn effects_round4_snapshot() -> (tempfile::TempDir, LocalSnapshot) {
    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(
        repo.path(),
        &[
            (
                "pkg/svc.go",
                "package pkg\nimport (\n\t\"database/sql\"\n\tmyos \"os\"\n)\ntype Store struct{}\nfunc (s *Store) Save(tx *sql.Tx) {}\nfunc Run(db *sql.DB, s *Store) error {\n\t_ = myos.Remove\n\treturn nil\n}\n",
            ),
            ("pkg/store_impl.go", "package pkg\n"),
            (
                "web/store.ts",
                "export const Store = { Save() { return 1; } };\n",
            ),
            (
                "app/worker.py",
                "import external_untracked\n\n\ndef keep():\n    return 1\n\n\ndef work():\n    return 1\n",
            ),
            ("app/clean.py", "def clean():\n    return 1\n"),
        ],
        "base",
    );
    common::repo::commit(
        repo.path(),
        &[
            (
                "pkg/svc.go",
                "package pkg\nimport (\n\t\"database/sql\"\n\tmyos \"os\"\n)\ntype Store struct{}\nfunc (s *Store) Save(tx *sql.Tx) {}\nfunc Run(db *sql.DB, s *Store) error {\n\ttx, err := db.Begin()\n\tif err != nil { return err }\n\ts.Save(tx)\n\tgo func() { _ = myos.WriteFile(\"out\", nil, 0600) }()\n\treturn tx.Commit()\n}\n",
            ),
            (
                "web/store.ts",
                "export const Store = { Save() { return 2; } };\n",
            ),
            (
                "app/worker.py",
                "import external_untracked\n\n\ndef keep():\n    return 1\n\n\ndef work():\n    return 2\n",
            ),
            ("app/clean.py", "def clean():\n    return 2\n"),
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

const ROUND4_EFFECTS_YAML: &str = r#"
schema_version: 1
effects:
  - id: ts.store.save
    match: { language: typescript, symbol: Store.Save }
    effect_kind: db_write
    implementation_refs: ["web/store.ts"]
  - id: go.store.save
    match: { language: go, symbol: Store.Save }
    effect_kind: db_write
    implementation_refs: ["pkg/store_impl.go"]
    guarantees: { durable_with_transaction: true }
"#;

const ROUND4_EFFECT_RULES: &str = r#"
schema_version: 1
rules:
  - id: GO-UNEXTRACTED-KIND
    version: 1
    title: Go event kind is unextracted
    kind: invariant
    required: true
    severity_on_violation: high
    owner: arch
    statement: Events require a transaction in Go.
    applies_to: { paths: ["pkg/svc.go"] }
    check: { kind: effect, rule: { kind: require_transaction, kinds: [event] } }
  - id: GO-UNEXTRACTED-COMPANION
    version: 1
    title: Go unextracted companion pattern
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: arch
    statement: Filesystem write requires kafka.Publish.
    applies_to: { paths: ["pkg/svc.go"] }
    check: { kind: effect, rule: { kind: require_companion, trigger_effects: ["filesystem"], required_effects: ["kafka.Publish"] } }
  - id: GO-ALIASED-OS-DETACHED
    version: 1
    title: Go aliased os.WriteFile in goroutine
    kind: invariant
    required: true
    severity_on_violation: high
    owner: arch
    statement: No detached os.WriteFile.
    applies_to: { paths: ["pkg/svc.go"] }
    check: { kind: effect, rule: { kind: forbid_detached, effects: ["os.WriteFile"] } }
  - id: GO-LANG-SCOPED-REGISTRY
    version: 1
    title: Go Store.Save binds to Go registry entry, not modified TS entry
    kind: invariant
    required: true
    severity_on_violation: high
    owner: db
    statement: Go Store.Save runs inside transaction.
    applies_to: { paths: ["pkg/svc.go"] }
    check: { kind: effect, rule: { kind: require_transaction, effects: ["go.store.save"] } }
  - id: PY-UNEXTRACTED-PATTERN
    version: 1
    title: Python unextracted pattern returns EFFECT_LEDGER_INCOMPLETE
    kind: invariant
    required: true
    severity_on_violation: high
    owner: arch
    statement: No detached celery.delay.
    applies_to: { paths: ["app/clean.py"] }
    check: { kind: effect, rule: { kind: forbid_detached, effects: ["celery.delay"] } }
  - id: PY-UNCHANGED-UNRESOLVED-IMPORT
    version: 1
    title: Python unchanged module-level unresolved import prevents false SUPPORTED
    kind: invariant
    required: true
    severity_on_violation: high
    owner: arch
    statement: No detached DB writes in worker.py.
    applies_to: { paths: ["app/worker.py"] }
    check: { kind: effect, rule: { kind: forbid_detached, kinds: [db_write] } }
"#;

#[test]
fn effect_checks_enforce_go_python_allowlists_language_filtered_registry_and_unchanged_unresolved_imports()
 {
    let (_repo, snap) = effects_round4_snapshot();
    let reduced = run_effects_full(&snap, ROUND4_EFFECT_RULES, ROUND4_EFFECTS_YAML);
    let status = |id: &str| {
        &reduced
            .obligations
            .iter()
            .find(|o| o.obligation.rule_id == id)
            .expect(id)
            .obligation
            .status
    };

    for id in [
        "GO-UNEXTRACTED-KIND",
        "GO-UNEXTRACTED-COMPANION",
        "PY-UNEXTRACTED-PATTERN",
    ] {
        assert!(
            matches!(
                status(id),
                ObligationStatus::Unknown { reason_code, .. } if reason_code == "EFFECT_LEDGER_INCOMPLETE"
            ),
            "{id}: {:?}",
            status(id)
        );
    }
    assert_eq!(
        status("GO-ALIASED-OS-DETACHED"),
        &ObligationStatus::Violated
    );
    assert_eq!(
        status("GO-LANG-SCOPED-REGISTRY"),
        &ObligationStatus::Supported
    );
    assert!(
        matches!(
            status("PY-UNCHANGED-UNRESOLVED-IMPORT"),
            ObligationStatus::Unknown { reason_code, .. } if reason_code == "EFFECT_UNRESOLVED"
        ),
        "{:?}",
        status("PY-UNCHANGED-UNRESOLVED-IMPORT")
    );
}
