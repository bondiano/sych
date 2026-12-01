//! Regression tests for Round 7 Spec Review fix:
//! - `check_semantic_symbols` never emitting bare builtin/global names (`eval`, `open`, `Popen`)
//!   for repository-defined LSP `SymbolFacts` (methods or module-local functions), stripping Rust
//!   `impl Type` / `impl Trait for Type` container prefixes, normalizing Go `(*Recv).Method`
//!   names, and qualifying repository definitions by module/package path across all 4 languages.

use std::collections::{BTreeMap, BTreeSet};

use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::{rule_checks, syntax};
use sych_core::architecture::{File, Model, NodeKind, Tree};
use sych_core::config::{EffectiveConfig, PolicyFiles, PolicyInput, ServerInput};
use sych_core::rule_checks::{RuleChecksInput, ScipProject, evaluate_rule_checks};
use sych_core::{
    BackendStatus, CodeRef, Completeness, DEFAULT_ATTENTION_THRESHOLD, EdgeSet, ExecutionOutcome,
    Language, ObligationStatus, PathClass, Producer, QueryStatus, ReduceInput, Reduced,
    ReviewLanguage, RunFacts, SchemaVersion, SemanticFacts, SourceSide, SymbolFacts, Timestamp,
    plan, reduce,
};

use super::common;

fn ready_empty_scip(language: Language, paths: &[&str]) -> ScipProject {
    let mut tree = Tree::new();
    let pkg = tree.child(tree.root(), NodeKind::Package, "pkg");
    let files = paths
        .iter()
        .map(|p| File {
            path: (*p).into(),
            module: pkg,
            test: false,
            lines: 10,
        })
        .collect();
    ScipProject {
        language,
        project: String::new(),
        status: BackendStatus::Ready,
        limitations: Vec::new(),
        model: Some(Model {
            tree,
            files,
            ..Model::default()
        }),
        indexed_paths: paths.iter().map(|p| (*p).to_owned()).collect(),
        unparsed: Vec::new(),
        unresolved: 0,
        unknowns: Vec::new(),
        symbol_uses: Vec::new(),
        local_positions: BTreeSet::new(),
        unresolved_calls: Vec::new(),
    }
}

fn make_sym(
    name: &str,
    kind: &str,
    container: &[&str],
    def: CodeRef,
    caller: CodeRef,
) -> SymbolFacts {
    SymbolFacts {
        name: name.into(),
        kind: kind.into(),
        container: container.iter().map(|c| (*c).to_owned()).collect(),
        definition: def,
        path_class: PathClass::Production,
        references: EdgeSet::unsupported(),
        readers: EdgeSet::not_applicable(),
        writers: EdgeSet::not_applicable(),
        callers: EdgeSet {
            status: QueryStatus::Answered,
            completeness: Completeness::CompleteForQuery,
            refs: vec![caller],
            external: Vec::new(),
            unresolved: Vec::new(),
        },
        calling_constructs: Vec::new(),
        callees: EdgeSet::unsupported(),
        type_definitions: EdgeSet::unsupported(),
        implementations: EdgeSet::unsupported(),
    }
}

fn sem_doc(snap: &LocalSnapshot, language: Language, symbols: Vec<SymbolFacts>) -> SemanticFacts {
    SemanticFacts {
        schema_version: SchemaVersion,
        source_snapshot_id: snap.snapshot.id.clone(),
        side: SourceSide::Head,
        language,
        status: BackendStatus::Ready,
        producer: Some(Producer {
            name: "test-lsp".into(),
            version: "0.1".into(),
            config_hash: None,
        }),
        position_encoding: None,
        build_configuration: BTreeMap::new(),
        query_scope: Vec::new(),
        symbols,
        diagnostics: Vec::new(),
        limitations: Vec::new(),
    }
}

fn cref(snap: &LocalSnapshot, path: &str, line: u32) -> CodeRef {
    snap.code_ref(SourceSide::Head, &path.parse().expect("path"), line, line)
        .expect("code_ref")
}

fn rust_ts_semantic_docs(snap: &LocalSnapshot) -> Vec<SemanticFacts> {
    vec![
        sem_doc(
            snap,
            Language::Rust,
            vec![
                make_sym(
                    "open",
                    "method",
                    &["impl Store"],
                    cref(snap, "src/store.rs", 3),
                    cref(snap, "src/store.rs", 11),
                ),
                make_sym(
                    "eval",
                    "method",
                    &["impl<T: for<'a> Fn(&'a str)> Runner<T> for GenericStore<T> where T: Send"],
                    cref(snap, "src/store.rs", 8),
                    cref(snap, "src/store.rs", 11),
                ),
                make_sym(
                    "open",
                    "function",
                    &[],
                    cref(snap, "src/lib.rs", 2),
                    cref(snap, "src/lib.rs", 3),
                ),
            ],
        ),
        sem_doc(
            snap,
            Language::Typescript,
            vec![
                make_sym(
                    "eval",
                    "method",
                    &["Expr"],
                    cref(snap, "web/clean.ts", 1),
                    cref(snap, "web/clean.ts", 4),
                ),
                make_sym(
                    "eval",
                    "function",
                    &[],
                    cref(snap, "web/clean.ts", 2),
                    cref(snap, "web/clean.ts", 5),
                ),
            ],
        ),
    ]
}

fn build_semantic_docs(snap: &LocalSnapshot) -> Vec<SemanticFacts> {
    let mut docs = rust_ts_semantic_docs(snap);
    docs.push(sem_doc(
        snap,
        Language::Python,
        vec![
            make_sym(
                "open",
                "method",
                &["Store"],
                cref(snap, "app/main.py", 2),
                cref(snap, "app/main.py", 7),
            ),
            make_sym(
                "Popen",
                "function",
                &[],
                cref(snap, "app/main.py", 4),
                cref(snap, "app/main.py", 7),
            ),
        ],
    ));
    docs.push(sem_doc(
        snap,
        Language::Go,
        vec![
            make_sym(
                "(*Store).Open",
                "method",
                &[],
                cref(snap, "pkg/store/store.go", 3),
                cref(snap, "pkg/store/store.go", 6),
            ),
            make_sym(
                "Eval",
                "function",
                &[],
                cref(snap, "pkg/store/store.go", 4),
                cref(snap, "pkg/store/store.go", 6),
            ),
        ],
    ));
    docs
}

fn run_with_semantic(snap: &LocalSnapshot, rules_yaml: &str) -> Reduced {
    let mut pf = PolicyFiles::default();
    pf.files.insert(
        ".sych/config.yaml".parse().expect("p"),
        b"schema_version: 1\nreview:\n  profiles: [project_rules]\n".to_vec(),
    );
    pf.files
        .insert(".sych/rules.yaml".parse().expect("p"), rules_yaml.into());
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
        semantic: build_semantic_docs(snap),
        syntax: syntax::collect(snap, &[]),
        ..RunFacts::default()
    };
    let review_plan = plan(
        &snap.snapshot.id,
        &snap.manifest,
        &effective.repository,
        &facts,
    );
    let scip = vec![
        ready_empty_scip(Language::Rust, &["src/lib.rs", "src/store.rs"]),
        ready_empty_scip(Language::Typescript, &["web/clean.ts"]),
        ready_empty_scip(Language::Python, &["app/main.py"]),
        ready_empty_scip(Language::Go, &["pkg/store/store.go"]),
    ];
    let check_facts = rule_checks::collect(snap, &effective.repository.rules, scip);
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

const SEMANTIC_SYMBOL_RULES: &str = r#"
schema_version: 1
rules:
  - id: RS-BARE-SAFE
    version: 1
    title: Rust methods and root fns do not match bare open/eval
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Bare open/eval must not match repo symbols.
    applies_to: { paths: ["src/**"] }
    check: { kind: forbid_symbol, languages: [rust], symbols: ["open", "eval"] }
  - id: RS-IMPL-STRIPPED
    version: 1
    title: Rust impl Store::open matches Store::open
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Store::open matches impl Store method.
    applies_to: { paths: ["src/store.rs"] }
    check: { kind: forbid_symbol, languages: [rust], symbols: ["Store::open"] }
  - id: RS-TRAIT-IMPL-STRIPPED
    version: 1
    title: Rust generic trait impl matches GenericStore::eval
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: GenericStore::eval matches trait impl method.
    applies_to: { paths: ["src/store.rs"] }
    check: { kind: forbid_symbol, languages: [rust], symbols: ["GenericStore::eval"] }
  - id: TS-BARE-EVAL-SAFE
    version: 1
    title: TS Expr.eval and module eval() do not match bare eval under semantic facts
    kind: invariant
    required: true
    severity_on_violation: critical
    owner: sec
    statement: No global eval.
    applies_to: { paths: ["web/clean.ts"] }
    check: { kind: forbid_symbol, languages: [typescript], symbols: ["eval"] }
  - id: TS-QUALIFIED-MATCH
    version: 1
    title: TS Expr.eval and web/clean.eval match qualified rules
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: arch
    statement: Qualified TS symbol matches.
    applies_to: { paths: ["web/clean.ts"] }
    check: { kind: forbid_symbol, languages: [typescript], symbols: ["Expr.eval"] }
  - id: PY-BARE-OPEN-POPEN-SAFE
    version: 1
    title: Python Store.open and def Popen() do not match bare open/Popen
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: No builtin open or bare Popen.
    applies_to: { paths: ["app/main.py"] }
    check: { kind: forbid_symbol, languages: [python], symbols: ["open", "Popen"] }
  - id: PY-QUALIFIED-MATCH
    version: 1
    title: Python app.main.Popen matches qualified rule
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: arch
    statement: Qualified Python symbol matches.
    applies_to: { paths: ["app/main.py"] }
    check: { kind: forbid_symbol, languages: [python], symbols: ["app.main.Popen"] }
  - id: GO-BARE-SAFE
    version: 1
    title: Go (*Store).Open and Eval do not match bare Open/Eval
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: sec
    statement: Bare Open/Eval do not match Go package items.
    applies_to: { paths: ["pkg/**"] }
    check: { kind: forbid_symbol, languages: [go], symbols: ["Open", "Eval"] }
  - id: GO-RECV-NORMALIZED
    version: 1
    title: Go (*Store).Open matches Store.Open
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: arch
    statement: Store.Open matches normalized Go receiver method.
    applies_to: { paths: ["pkg/**"] }
    check: { kind: forbid_symbol, languages: [go], symbols: ["Store.Open"] }
"#;

#[test]
fn semantic_symbols_qualify_repo_definitions_and_strip_impl_containers() {
    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(
        repo.path(),
        &[
            ("src/lib.rs", "pub mod store;\n"),
            ("src/store.rs", "pub struct Store;\n"),
            ("web/clean.ts", "export const x = 0;\n"),
            ("app/main.py", "X = 0\n"),
            ("pkg/store/store.go", "package store\n"),
        ],
        "base",
    );
    common::repo::commit(
        repo.path(),
        &[
            (
                "src/lib.rs",
                "pub mod store;\npub fn open() -> usize { 1 }\npub fn use_root() -> usize { open() }\n",
            ),
            (
                "src/store.rs",
                "pub struct Store;\nimpl Store {\n    pub fn open(&self) -> usize { 1 }\n}\npub trait Runner<T> { fn eval(&self) -> usize; }\npub struct GenericStore<T>(pub T);\nimpl<T: for<'a> Fn(&'a str)> Runner<T> for GenericStore<T> where T: Send {\n    fn eval(&self) -> usize { 2 }\n}\npub fn call_both<F: for<'a> Fn(&'a str) + Send>(s: &Store, g: &GenericStore<F>) -> usize {\n    s.open() + g.eval()\n}\n",
            ),
            (
                "web/clean.ts",
                "export class Expr { eval(): number { return 1; } }\nexport function eval(s: string): string { return s; }\nexport function run(e: Expr): string {\n  const n = e.eval();\n  return eval(String(n));\n}\n",
            ),
            (
                "app/main.py",
                "class Store:\n    def open(self):\n        return 1\ndef Popen():\n    return 2\ndef run(s):\n    return s.open() + Popen()\n",
            ),
            (
                "pkg/store/store.go",
                "package store\ntype Store struct{}\nfunc (s *Store) Open() int { return 1 }\nfunc Eval() int { return 2 }\nfunc Run(s *Store) int {\n\treturn s.Open() + Eval()\n}\n",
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

    let reduced = run_with_semantic(&snap, SEMANTIC_SYMBOL_RULES);
    let status = |id: &str| {
        &reduced
            .obligations
            .iter()
            .find(|o| o.obligation.rule_id == id)
            .expect(id)
            .obligation
            .status
    };

    for safe_id in [
        "RS-BARE-SAFE",
        "TS-BARE-EVAL-SAFE",
        "PY-BARE-OPEN-POPEN-SAFE",
        "GO-BARE-SAFE",
    ] {
        assert_eq!(
            status(safe_id),
            &ObligationStatus::Supported,
            "{safe_id}: {:?}",
            status(safe_id)
        );
    }
    for viol_id in [
        "RS-IMPL-STRIPPED",
        "RS-TRAIT-IMPL-STRIPPED",
        "TS-QUALIFIED-MATCH",
        "PY-QUALIFIED-MATCH",
        "GO-RECV-NORMALIZED",
    ] {
        assert_eq!(
            status(viol_id),
            &ObligationStatus::Violated,
            "{viol_id}: {:?}",
            status(viol_id)
        );
    }
}
