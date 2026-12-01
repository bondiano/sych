//! Regression tests for `forbid_edge` wrapper-chain/untouched-caller attribution with waivers
//! and `effect` three-valued `UNKNOWN` honesty under missing or truncated `SyntaxFacts`.

use std::collections::{BTreeMap, BTreeSet};

use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::syntax;
use sych_core::architecture::{
    File, FileId, Item, ItemId, ItemKind, Model, NodeKind, Reference, Tree, Wrapper,
};
use sych_core::config::{EffectiveConfig, PolicyFiles, PolicyInput, ServerInput};
use sych_core::rule_checks::{RuleCheckFacts, RuleChecksInput, ScipProject, evaluate_rule_checks};
use sych_core::{
    BackendStatus, Completeness, DEFAULT_ATTENTION_THRESHOLD, EdgeSet, ExecutionOutcome, Language,
    ObligationStatus, PathClass, Producer, QueryStatus, Recommendation, ReduceInput,
    ReviewLanguage, RunFacts, SchemaVersion, SemanticFacts, SourceSide, SymbolFacts, Timestamp,
    plan, reduce,
};

use super::common;

fn build_wrapper_model() -> Model {
    let mut tree = Tree::new();
    let pkg = tree.child(tree.root(), NodeKind::Package, "my-app");
    let domain = tree.child(pkg, NodeKind::Module, "domain");
    let orders = tree.child(domain, NodeKind::Module, "orders");
    let facade = tree.child(pkg, NodeKind::Module, "facade");
    let infra = tree.child(pkg, NodeKind::Module, "infra");
    let postgres = tree.child(infra, NodeKind::Module, "postgres");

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
    let mut model = Model {
        tree,
        files: vec![
            File {
                path: "src/domain/orders.rs".into(),
                module: orders,
                test: false,
                lines: 3,
            },
            File {
                path: "src/facade.rs".into(),
                module: facade,
                test: false,
                lines: 3,
            },
            File {
                path: "src/infra/postgres.rs".into(),
                module: postgres,
                test: false,
                lines: 1,
            },
        ],
        items: vec![
            fn_item("create_order", orders, 0),
            fn_item("run_db", facade, 1),
            fn_item("exec_raw", postgres, 2),
        ],
        references: vec![
            Reference {
                file: FileId::new(0),
                line: 2,
                from: orders,
                holder: Some(ItemId::new(0)),
                item: ItemId::new(1),
                copies: false,
                test: false,
            },
            Reference {
                file: FileId::new(1),
                line: 2,
                from: facade,
                holder: Some(ItemId::new(1)),
                item: ItemId::new(2),
                copies: false,
                test: false,
            },
        ],
        ..Model::default()
    };
    model.wrappers.insert(
        ItemId::new(1),
        Wrapper::Forwarder {
            target: ItemId::new(2),
            fields: Vec::new(),
        },
    );
    model
}

fn wrapper_semantic_facts(snap: &LocalSnapshot) -> RunFacts {
    let caller_ref = snap
        .code_ref(
            SourceSide::Head,
            &"src/domain/orders.rs".parse().expect("p"),
            2,
            2,
        )
        .expect("caller_ref");
    let facade_def = snap
        .code_ref(SourceSide::Head, &"src/facade.rs".parse().expect("p"), 1, 3)
        .expect("facade_def");
    RunFacts {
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
            query_scope: vec!["src/facade.rs".into()],
            symbols: vec![SymbolFacts {
                name: "run_db".into(),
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
                    refs: vec![caller_ref],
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
    }
}

fn build_effective(rules_yaml: &str) -> EffectiveConfig {
    let mut pf = PolicyFiles::default();
    pf.files.insert(
        ".sych/config.yaml".parse().expect("p"),
        b"schema_version: 1\nreview:\n  profiles: [project_rules]\n".to_vec(),
    );
    pf.files
        .insert(".sych/rules.yaml".parse().expect("p"), rules_yaml.into());
    EffectiveConfig::build(
        &ServerInput {
            origin: "<engine>",
            text: None,
        },
        &PolicyInput {
            origin: "refs/heads/main",
            files: &pf,
        },
    )
    .expect("effective")
}

#[test]
fn forbid_edge_catches_untouched_caller_via_modified_wrapper_and_preserves_caller_waiver() {
    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(
        repo.path(),
        &[
            (
                "src/domain/orders.rs",
                "pub fn create_order() {\n    crate::facade::run_db();\n}\n",
            ),
            ("src/facade.rs", "pub fn run_db() {}\n"),
            ("src/infra/postgres.rs", "pub fn exec_raw() {}\n"),
        ],
        "base",
    );
    common::repo::commit(
        repo.path(),
        &[(
            "src/facade.rs",
            "pub fn run_db() {\n    crate::infra::postgres::exec_raw();\n}\n",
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

    let facts = wrapper_semantic_facts(&snap);
    let rules_yaml = "schema_version: 1\nrules:\n  - id: DOMAIN-NO-INFRA\n    version: 1\n    title: Domain stays independent of infra\n    kind: invariant\n    required: true\n    severity_on_violation: high\n    owner: arch\n    statement: Domain must not depend on infra.\n    applies_to: { paths: [\"src/domain/**\"] }\n    exceptions:\n      - { paths: [\"src/domain/orders.rs\"], reason: legacy order flow, owner: arch-lead, author: dev, until: v2 }\n    check:\n      kind: forbid_edge\n      from: [\"my_app::domain\"]\n      to: [\"crate::infra\"]\n";
    let effective = build_effective(rules_yaml);
    let review_plan = plan(
        &snap.snapshot.id,
        &snap.manifest,
        &effective.repository,
        &facts,
    );
    let check_facts = RuleCheckFacts {
        scip_projects: vec![ScipProject {
            language: Language::Rust,
            project: String::new(),
            status: BackendStatus::Ready,
            limitations: Vec::new(),
            model: Some(build_wrapper_model()),
            indexed_paths: [
                "src/domain/orders.rs",
                "src/facade.rs",
                "src/infra/postgres.rs",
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
    let out = evaluate_rule_checks(&RuleChecksInput {
        snapshot: &snap.snapshot,
        manifest: &snap.manifest,
        plan: &review_plan,
        facts: &facts,
        check_facts: &check_facts,
        reader: &snap,
        language: ReviewLanguage::En,
        now: Timestamp::UNIX_EPOCH,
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
        now: Timestamp::UNIX_EPOCH,
        block_on: &[],
    });
    assert_eq!(
        reduced.obligations[0].obligation.status,
        ObligationStatus::Violated
    );
    assert_eq!(
        reduced.findings[0].anchors[0].path.as_str(),
        "src/domain/orders.rs"
    );
    assert_eq!(reduced.obligations[0].obligation.waivers.len(), 1);
    assert_eq!(
        reduced.recommendation,
        Recommendation::NoBlockingFindingsInScope
    );
}

#[test]
fn effect_checks_report_unknown_when_syntax_facts_are_truncated_or_missing() {
    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(repo.path(), &[("db/repo.go", "package db\n")], "base");
    common::repo::commit(
        repo.path(),
        &[(
            "db/repo.go",
            "package db\n\nfunc Clean() int {\n\treturn 1\n}\n",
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
    let rules_yaml = "schema_version: 1\nrules:\n  - id: EFFECT-TX\n    version: 1\n    title: Writes run in tx\n    kind: invariant\n    required: true\n    severity_on_violation: high\n    owner: storage\n    statement: Writes run in tx.\n    applies_to: { paths: [\"db/**\"] }\n    check:\n      kind: effect\n      rule: { kind: require_transaction, kinds: [db_write] }\n";
    let effective = build_effective(rules_yaml);

    let eval_with = |facts: &RunFacts| {
        let review_plan = plan(
            &snap.snapshot.id,
            &snap.manifest,
            &effective.repository,
            facts,
        );
        evaluate_rule_checks(&RuleChecksInput {
            snapshot: &snap.snapshot,
            manifest: &snap.manifest,
            plan: &review_plan,
            facts,
            check_facts: &RuleCheckFacts::default(),
            reader: &snap,
            language: ReviewLanguage::En,
            now: Timestamp::UNIX_EPOCH,
        })
    };

    let missing = eval_with(&RunFacts::default());
    assert!(matches!(
        &missing.assessments[0].status,
        ObligationStatus::Unknown { reason_code, .. } if reason_code == "EFFECT_UNRESOLVED"
    ));

    let mut truncated_syntax = syntax::collect(&snap, &[]);
    for doc in &mut truncated_syntax {
        if doc.side == SourceSide::Head {
            doc.limitations
                .push("db/repo.go: 200 of 250 facts kept".into());
        }
    }
    let truncated = eval_with(&RunFacts {
        syntax: truncated_syntax,
        ..RunFacts::default()
    });
    assert!(matches!(
        &truncated.assessments[0].status,
        ObligationStatus::Unknown { reason_code, .. } if reason_code == "EFFECT_UNRESOLVED"
    ));
}
