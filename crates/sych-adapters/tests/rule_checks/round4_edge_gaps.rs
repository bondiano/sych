//! Regression tests for Round 4 Fix 2:
//! - `forbid_edge` returning `SCIP_INDEX_PARTIAL` (`UNKNOWN`) when non-test `layout_only` project
//!   files are absent from `project.indexed_paths` or when a rule matches via semantic
//!   `linked_paths`.

use std::collections::{BTreeMap, BTreeSet};

use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::syntax;
use sych_core::architecture::{
    File, FileId, Item, ItemId, ItemKind, Model, NodeKind, Reference, Tree,
};
use sych_core::config::{EffectiveConfig, PolicyFiles, PolicyInput, ServerInput};
use sych_core::rule_checks::{RuleCheckFacts, RuleChecksInput, ScipProject, evaluate_rule_checks};
use sych_core::{
    BackendStatus, Completeness, EdgeSet, Language, ObligationStatus, PathClass, Producer,
    QueryStatus, ReviewLanguage, ReviewPlan, RunFacts, SchemaVersion, SemanticFacts, SourceSide,
    SymbolFacts, Timestamp, plan,
};

use super::{common, run_rule_checks};

#[test]
fn forbid_edge_reports_scip_index_partial_on_layout_only_files_and_semantic_links() {
    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(
        repo.path(),
        &[
            (
                "crates/domain/src/orders.rs",
                "pub fn order() { facade::run(); }\n",
            ),
            (
                "crates/domain/src/billing.rs",
                "pub fn bill() { facade::run(); }\n",
            ),
            ("crates/facade/src/lib.rs", "pub fn run() {}\n"),
            ("crates/facade/src/unindexed.rs", "pub fn extra() {}\n"),
            ("crates/facade/tests/e2e.rs", "#[test] fn t() {}\n"),
        ],
        "base",
    );
    common::repo::commit(
        repo.path(),
        &[(
            "crates/facade/src/lib.rs",
            "pub fn run() {\n    let _ = 1;\n}\n",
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

    check_layout_only_forbid_edge(&snap);
    let (facts, review_plan) = build_semantic_linked_plan(&snap);
    assert_eq!(review_plan.obligations[0].linked_paths.len(), 2);
    check_linked_missing_and_partial(&snap, &facts, &review_plan);
    check_linked_violation(&snap, &facts, &review_plan);
}

fn check_layout_only_forbid_edge(snap: &LocalSnapshot) {
    let mut tree = Tree::new();
    let pkg = tree.child(tree.root(), NodeKind::Package, "facade");
    let lib_mod = tree.child(pkg, NodeKind::Module, "lib");
    let rules_facade = "schema_version: 1\nrules:\n  - id: FACADE-EDGE\n    version: 1\n    title: Facade independent\n    kind: invariant\n    required: true\n    severity_on_violation: high\n    owner: arch\n    statement: Facade must not depend on infra.\n    applies_to: { paths: [\"crates/facade/**\"] }\n    check: { kind: forbid_edge, from: [\"crate\"], to: [\"crate::infra\"] }\n  - id: FACADE-E2E-EDGE\n    version: 1\n    title: E2E independent\n    kind: invariant\n    required: true\n    severity_on_violation: medium\n    owner: arch\n    statement: E2E tests must not depend on internal.\n    applies_to: { paths: [\"crates/facade/**\"] }\n    check: { kind: forbid_edge, from: [\"crate::e2e\"], to: [\"crate::internal\"] }\n";

    let scip_with_extra = |extra_path: &str, test: bool| ScipProject {
        language: Language::Rust,
        project: "crates/facade".into(),
        status: BackendStatus::Ready,
        limitations: Vec::new(),
        model: Some(Model {
            tree: tree.clone(),
            files: vec![
                File {
                    path: "crates/facade/src/lib.rs".into(),
                    module: lib_mod,
                    test: false,
                    lines: 3,
                },
                File {
                    path: extra_path.into(),
                    module: tree.root(),
                    test,
                    lines: 1,
                },
            ],
            ..Model::default()
        }),
        indexed_paths: ["crates/facade/src/lib.rs".to_owned()]
            .into_iter()
            .collect(),
        unparsed: Vec::new(),
        unresolved: 0,
        unknowns: Vec::new(),
        symbol_uses: Vec::new(),
        local_positions: BTreeSet::new(),
        unresolved_calls: Vec::new(),
    };

    let (_, _, res_prod) = run_rule_checks(
        snap,
        rules_facade,
        vec![scip_with_extra("crates/facade/src/unindexed.rs", false)],
    );
    assert!(matches!(
        &res_prod.obligations[0].obligation.status,
        ObligationStatus::Unknown { reason_code, .. } if reason_code == "SCIP_INDEX_PARTIAL"
    ));

    let (_, _, res_test) = run_rule_checks(
        snap,
        rules_facade,
        vec![scip_with_extra("crates/facade/tests/e2e.rs", true)],
    );
    assert_eq!(
        res_test.obligations[0].obligation.status,
        ObligationStatus::Supported
    );
    assert!(matches!(
        &res_test.obligations[1].obligation.status,
        ObligationStatus::Unknown { reason_code, .. } if reason_code == "SCIP_INDEX_PARTIAL"
    ));
}

fn build_semantic_linked_plan(snap: &LocalSnapshot) -> (RunFacts, ReviewPlan) {
    let orders_ref = snap
        .code_ref(
            SourceSide::Head,
            &"crates/domain/src/orders.rs".parse().expect("p"),
            1,
            1,
        )
        .expect("orders");
    let billing_ref = snap
        .code_ref(
            SourceSide::Head,
            &"crates/domain/src/billing.rs".parse().expect("p"),
            1,
            1,
        )
        .expect("billing");
    let facade_def = snap
        .code_ref(
            SourceSide::Head,
            &"crates/facade/src/lib.rs".parse().expect("p"),
            1,
            3,
        )
        .expect("facade");

    let mut pf = PolicyFiles::default();
    pf.files.insert(
        ".sych/config.yaml".parse().expect("p"),
        b"schema_version: 1\nreview:\n  profiles: [project_rules]\n".to_vec(),
    );
    pf.files.insert(
        ".sych/rules.yaml".parse().expect("p"),
        b"schema_version: 1\nrules:\n  - id: DOMAIN-LINKED\n    version: 1\n    title: Domain independent of infra\n    kind: invariant\n    required: true\n    severity_on_violation: high\n    owner: arch\n    statement: Domain must not depend on infra.\n    applies_to: { paths: [\"crates/domain/**\"] }\n    check: { kind: forbid_edge, from: [\"crates/domain/**\"], to: [\"crates/infra/**\"] }\n"
            .to_vec(),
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
    let facts = RunFacts {
        semantic: vec![SemanticFacts {
            schema_version: SchemaVersion,
            source_snapshot_id: snap.snapshot.id.clone(),
            side: SourceSide::Head,
            language: Language::Rust,
            status: BackendStatus::Ready,
            producer: Some(Producer {
                name: "test".into(),
                version: "0.1".into(),
                config_hash: None,
            }),
            position_encoding: None,
            build_configuration: BTreeMap::new(),
            query_scope: vec!["crates/facade/src/lib.rs".into()],
            symbols: vec![SymbolFacts {
                name: "run".into(),
                kind: "function".into(),
                container: Vec::new(),
                definition: facade_def,
                path_class: PathClass::Production,
                references: EdgeSet::unsupported(),
                readers: EdgeSet::not_applicable(),
                writers: EdgeSet::not_applicable(),
                callers: EdgeSet {
                    status: QueryStatus::Answered,
                    completeness: Completeness::Partial,
                    refs: vec![orders_ref, billing_ref],
                    external: Vec::new(),
                    unresolved: Vec::new(),
                },
                calling_constructs: Vec::new(),
                callees: EdgeSet::unsupported(),
                type_definitions: EdgeSet::unsupported(),
                implementations: EdgeSet::unsupported(),
            }],
            diagnostics: Vec::new(),
            limitations: Vec::new(),
        }],
        syntax: syntax::collect(snap, &[]),
        ..RunFacts::default()
    };
    let review_plan = plan(
        &snap.snapshot.id,
        &snap.manifest,
        &effective.repository,
        &facts,
    );
    (facts, review_plan)
}

fn check_linked_missing_and_partial(
    snap: &LocalSnapshot,
    facts: &RunFacts,
    review_plan: &ReviewPlan,
) {
    let eval = |project: &str, indexed: &[&str]| {
        let mut tree = Tree::new();
        let pkg = tree.child(tree.root(), NodeKind::Package, "pkg");
        let files = indexed
            .iter()
            .map(|p| File {
                path: (*p).into(),
                module: pkg,
                test: false,
                lines: 1,
            })
            .collect();
        let cf = RuleCheckFacts {
            scip_projects: vec![ScipProject {
                language: Language::Rust,
                project: project.into(),
                status: BackendStatus::Ready,
                limitations: Vec::new(),
                model: Some(Model {
                    tree,
                    files,
                    ..Model::default()
                }),
                indexed_paths: indexed.iter().map(|p| (*p).to_owned()).collect(),
                unparsed: Vec::new(),
                unresolved: 0,
                unknowns: Vec::new(),
                symbol_uses: Vec::new(),
                local_positions: BTreeSet::new(),
                unresolved_calls: Vec::new(),
            }],
            ..RuleCheckFacts::default()
        };
        evaluate_rule_checks(&RuleChecksInput {
            snapshot: &snap.snapshot,
            manifest: &snap.manifest,
            plan: review_plan,
            facts,
            check_facts: &cf,
            reader: snap,
            language: ReviewLanguage::En,
            now: Timestamp::UNIX_EPOCH,
        })
    };

    let out_missing = eval("crates/facade", &["crates/facade/src/lib.rs"]);
    assert!(matches!(
        &out_missing.assessments[0].status,
        ObligationStatus::Unknown { reason_code, .. } if reason_code == "SCIP_INDEX_PARTIAL"
    ));

    let out_second = eval(
        "",
        &["crates/facade/src/lib.rs", "crates/domain/src/orders.rs"],
    );
    assert!(matches!(
        &out_second.assessments[0].status,
        ObligationStatus::Unknown { reason_code, .. } if reason_code == "SCIP_INDEX_PARTIAL"
    ));
}

fn check_linked_violation(snap: &LocalSnapshot, facts: &RunFacts, review_plan: &ReviewPlan) {
    let mut viol_tree = Tree::new();
    let dom_pkg = viol_tree.child(viol_tree.root(), NodeKind::Package, "domain");
    let inf_pkg = viol_tree.child(viol_tree.root(), NodeKind::Package, "infra");
    let viol_facts = RuleCheckFacts {
        scip_projects: vec![ScipProject {
            language: Language::Rust,
            project: String::new(),
            status: BackendStatus::Ready,
            limitations: Vec::new(),
            model: Some(Model {
                tree: viol_tree,
                files: vec![
                    File {
                        path: "crates/domain/src/billing.rs".into(),
                        module: dom_pkg,
                        test: false,
                        lines: 1,
                    },
                    File {
                        path: "crates/infra/src/db.rs".into(),
                        module: inf_pkg,
                        test: false,
                        lines: 1,
                    },
                ],
                items: vec![Item {
                    name: "raw_sql".into(),
                    owner: inf_pkg,
                    module: None,
                    file: Some(FileId::new(1)),
                    kind: ItemKind::Function,
                    parent: None,
                    trait_impl: false,
                    takes_self: false,
                    holds_nothing: false,
                }],
                references: vec![Reference {
                    file: FileId::new(0),
                    line: 1,
                    from: dom_pkg,
                    holder: None,
                    item: ItemId::new(0),
                    copies: false,
                    test: false,
                }],
                ..Model::default()
            }),
            indexed_paths: [
                "crates/facade/src/lib.rs",
                "crates/domain/src/orders.rs",
                "crates/domain/src/billing.rs",
                "crates/infra/src/db.rs",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            unparsed: Vec::new(),
            unresolved: 0,
            unknowns: Vec::new(),
            symbol_uses: Vec::new(),
            local_positions: BTreeSet::new(),
            unresolved_calls: Vec::new(),
        }],
        ..RuleCheckFacts::default()
    };
    let out_viol = evaluate_rule_checks(&RuleChecksInput {
        snapshot: &snap.snapshot,
        manifest: &snap.manifest,
        plan: review_plan,
        facts,
        check_facts: &viol_facts,
        reader: snap,
        language: ReviewLanguage::En,
        now: Timestamp::UNIX_EPOCH,
    });
    assert_eq!(out_viol.assessments[0].status, ObligationStatus::Violated);
    assert_eq!(
        out_viol.evidence[0].code_refs[0].path.as_str(),
        "crates/domain/src/billing.rs"
    );
}
