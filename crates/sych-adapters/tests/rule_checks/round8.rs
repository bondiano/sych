//! Regression tests for Round 8 Spec Review AST symbol scoping fixes (without SCIP):
//! 1. `PySymbols::walk_py_scope` walking parameter default values, parameter annotations, and
//!    `return_type` in the enclosing scope before binding parameter names.
//! 2. `PySymbols::walk_comprehension` isolating `list_comprehension`, `set_comprehension`,
//!    `dictionary_comprehension`, and `generator_expression` in their own `locals` scope,
//!    evaluating `for_in_clause` iterables before binding targets and not leaking bindings.
//! 3. `GoSymbols` binding `range_clause` `:=` iteration variables after walking `right`, and
//!    pushing dedicated lexical scopes for `for`/`if`/`switch` headers and switch cases so
//!    header `short_var_declaration`s do not leak into the enclosing function.

use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_core::ObligationStatus;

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

const PY_SIG_AND_COMP_RULES: &str = r#"
schema_version: 1
rules:
  - id: PY-DEFAULT-PARAM
    version: 1
    title: Forbidden call in default parameter value
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: No os.getenv in default parameter.
    applies_to: { paths: ["app/defaults.py"] }
    check: { kind: forbid_symbol, languages: [python], symbols: ["os.getenv"] }
  - id: PY-TYPED-DEFAULT-SHADOW-PARAM
    version: 1
    title: Typed default evaluated before parameter os is bound
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Default expression evaluated in enclosing scope before binding param os.
    applies_to: { paths: ["app/typed_default.py"] }
    check: { kind: forbid_symbol, languages: [python], symbols: ["os.getenv"] }
  - id: PY-LAMBDA-DEFAULT
    version: 1
    title: Forbidden call in lambda default parameter
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: No os.getenv in lambda default.
    applies_to: { paths: ["app/lam.py"] }
    check: { kind: forbid_symbol, languages: [python], symbols: ["os.getenv"] }
  - id: PY-PARAM-ANNOT
    version: 1
    title: Forbidden imported symbol in parameter annotation
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: No subprocess.Popen in parameter annotation.
    applies_to: { paths: ["app/param_annot.py"] }
    check: { kind: forbid_symbol, languages: [python], symbols: ["subprocess.Popen"] }
  - id: PY-RETURN-ANNOT
    version: 1
    title: Forbidden attribute in return_type annotation
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: No os.PathLike in return annotation.
    applies_to: { paths: ["app/ret_annot.py"] }
    check: { kind: forbid_symbol, languages: [python], symbols: ["os.PathLike"] }
  - id: PY-COMP-SHADOW-SAFE
    version: 1
    title: Shadowed comprehension targets do not falsely report Violated without SCIP
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Shadowed os in comprehensions is local.
    applies_to: { paths: ["app/comp_safe.py"] }
    check: { kind: forbid_symbol, languages: [python], symbols: ["os.getenv"] }
  - id: PY-COMP-NO-LEAK
    version: 1
    title: Comprehension target does not leak into enclosing function
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Comprehension variable os must not suppress later os.getenv call.
    applies_to: { paths: ["app/comp_leak.py"] }
    check: { kind: forbid_symbol, languages: [python], symbols: ["os.getenv"] }
  - id: PY-COMP-ITER-BEFORE-BIND
    version: 1
    title: Comprehension iterable evaluated before target binding
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Iterable os.environ is evaluated in outer scope before os target binds.
    applies_to: { paths: ["app/comp_iter.py"] }
    check: { kind: forbid_symbol, languages: [python], symbols: ["os.environ"] }
"#;

#[test]
fn python_signature_defaults_annotations_and_comprehensions_scope_honestly() {
    let base = [
        (
            "app/defaults.py",
            "import os\n\ndef keep():\n    return 0\n",
        ),
        (
            "app/typed_default.py",
            "import os\n\ndef keep():\n    return 0\n",
        ),
        ("app/lam.py", "import os\n\ndef keep():\n    return 0\n"),
        (
            "app/param_annot.py",
            "from subprocess import Popen\n\ndef keep():\n    return 0\n",
        ),
        (
            "app/ret_annot.py",
            "import os\n\ndef keep():\n    return 0\n",
        ),
        (
            "app/comp_safe.py",
            "import os\n\ndef keep():\n    return 0\n",
        ),
        (
            "app/comp_leak.py",
            "import os\n\ndef keep():\n    return 0\n",
        ),
        (
            "app/comp_iter.py",
            "import os\n\ndef keep():\n    return 0\n",
        ),
    ];
    let head = [
        (
            "app/defaults.py",
            "import os\n\ndef keep():\n    return 0\n\ndef handler(tok=os.getenv(\"SECRET\")):\n    return tok\n",
        ),
        (
            "app/typed_default.py",
            "import os\n\ndef keep():\n    return 0\n\ndef handler(os: str = os.getenv(\"SECRET\")):\n    return os\n",
        ),
        (
            "app/lam.py",
            "import os\n\ndef keep():\n    return 0\n\ndef make_fn():\n    return lambda os=os.getenv(\"SECRET\"): os\n",
        ),
        (
            "app/param_annot.py",
            "from subprocess import Popen\n\ndef keep():\n    return 0\n\ndef spawn(proc: list[Popen]):\n    return len(proc)\n",
        ),
        (
            "app/ret_annot.py",
            "import os\n\ndef keep():\n    return 0\n\ndef out_path(p: str) -> os.PathLike:\n    return p\n",
        ),
        (
            "app/comp_safe.py",
            "import os\n\ndef keep():\n    return 0\n\ndef collect(mocks, pairs):\n    a = [os.getenv(\"X\") for os in mocks]\n    b = {os.getenv(\"X\") for os in mocks}\n    c = {k: os.getenv(k) for k, os in pairs if os.ready()}\n    d = list(os.getenv(\"X\") for os in mocks)\n    return len(a) + len(b) + len(c) + len(d)\n",
        ),
        (
            "app/comp_leak.py",
            "import os\n\ndef keep():\n    return 0\n\ndef leak_check(mocks):\n    _ = [os.getenv(\"X\") for os in mocks]\n    return os.getenv(\"REAL_SECRET\")\n",
        ),
        (
            "app/comp_iter.py",
            "import os\n\ndef keep():\n    return 0\n\ndef iter_check():\n    return [os for os in os.environ]\n",
        ),
    ];
    let (_repo, snap) = make_snap(&base, &head);
    let (_, _, res) = run_rule_checks(&snap, PY_SIG_AND_COMP_RULES, Vec::new());
    let status = |id: &str| {
        &res.obligations
            .iter()
            .find(|o| o.obligation.rule_id == id)
            .expect(id)
            .obligation
            .status
    };

    for violated in [
        "PY-DEFAULT-PARAM",
        "PY-TYPED-DEFAULT-SHADOW-PARAM",
        "PY-LAMBDA-DEFAULT",
        "PY-PARAM-ANNOT",
        "PY-RETURN-ANNOT",
        "PY-COMP-NO-LEAK",
        "PY-COMP-ITER-BEFORE-BIND",
    ] {
        assert_eq!(
            status(violated),
            &ObligationStatus::Violated,
            "{violated}: {:?}",
            status(violated)
        );
    }
    assert!(
        matches!(
            status("PY-COMP-SHADOW-SAFE"),
            ObligationStatus::Unknown { reason_code, .. } if reason_code == "SCIP_INDEX_UNAVAILABLE"
        ),
        "expected UNKNOWN(SCIP_INDEX_UNAVAILABLE), got {:?}",
        status("PY-COMP-SHADOW-SAFE")
    );
}

const GO_SCOPE_RULES: &str = r#"
schema_version: 1
rules:
  - id: GO-RANGE-SHADOW-SAFE
    version: 1
    title: Range-clause shadowed os does not falsely report Violated without SCIP
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Shadowed range variable os is local.
    applies_to: { paths: ["pkg/range_safe.go"] }
    check: { kind: forbid_symbol, languages: [go], symbols: ["os.Getenv"] }
  - id: GO-RANGE-ITER-BEFORE-BIND
    version: 1
    title: Range-clause right expression evaluated before left binding
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: os.Environ in range header is evaluated in enclosing scope.
    applies_to: { paths: ["pkg/range_iter.go"] }
    check: { kind: forbid_symbol, languages: [go], symbols: ["os.Environ"] }
  - id: GO-IF-INIT-NO-LEAK
    version: 1
    title: if-initializer short_var_declaration does not leak past if statement
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Real os.Getenv after if-init shadow is caught.
    applies_to: { paths: ["pkg/if_leak.go"] }
    check: { kind: forbid_symbol, languages: [go], symbols: ["os.Getenv"] }
  - id: GO-FOR-INIT-NO-LEAK
    version: 1
    title: for-clause initializer does not leak past for statement
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Real os.Getenv after for-init shadow is caught.
    applies_to: { paths: ["pkg/for_leak.go"] }
    check: { kind: forbid_symbol, languages: [go], symbols: ["os.Getenv"] }
  - id: GO-SWITCH-SHADOW-SAFE
    version: 1
    title: Expression and type switch headers bind in case bodies
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Switch header bindings shadow imported os inside cases.
    applies_to: { paths: ["pkg/switch_safe.go"] }
    check: { kind: forbid_symbol, languages: [go], symbols: ["os.Getenv"] }
  - id: GO-SWITCH-INIT-NO-LEAK
    version: 1
    title: Expression and type switch headers do not leak past switch statement
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: Real os.Getenv after switch shadow is caught.
    applies_to: { paths: ["pkg/switch_leak.go"] }
    check: { kind: forbid_symbol, languages: [go], symbols: ["os.Getenv"] }
"#;

#[test]
fn go_range_clause_and_header_initializers_bind_without_leaking() {
    let base = [
        (
            "pkg/range_safe.go",
            "package pkg\nimport \"os\"\nvar _ = os.Args\n",
        ),
        (
            "pkg/range_iter.go",
            "package pkg\nimport \"os\"\nvar _ = os.Args\n",
        ),
        (
            "pkg/if_leak.go",
            "package pkg\nimport \"os\"\nvar _ = os.Args\n",
        ),
        (
            "pkg/for_leak.go",
            "package pkg\nimport \"os\"\nvar _ = os.Args\n",
        ),
        (
            "pkg/switch_safe.go",
            "package pkg\nimport \"os\"\nvar _ = os.Args\n",
        ),
        (
            "pkg/switch_leak.go",
            "package pkg\nimport \"os\"\nvar _ = os.Args\n",
        ),
    ];
    let head = [
        (
            "pkg/range_safe.go",
            "package pkg\nimport \"os\"\nvar _ = os.Args\ntype Client interface{ Getenv(string) string }\nfunc ReadAll(clients []Client) string {\n\tfor _, os := range clients {\n\t\t_ = os.Getenv(\"X\")\n\t}\n\treturn \"ok\"\n}\n",
        ),
        (
            "pkg/range_iter.go",
            "package pkg\nimport \"os\"\nvar _ = os.Args\nfunc ReadEnv() int {\n\tn := 0\n\tfor _, os := range os.Environ() {\n\t\tn += len(os)\n\t}\n\treturn n\n}\n",
        ),
        (
            "pkg/if_leak.go",
            "package pkg\nimport \"os\"\nvar _ = os.Args\ntype Mock struct{}\nfunc (Mock) Ready() bool { return true }\nfunc (Mock) Getenv(k string) string { return k }\nfunc mock() Mock { return Mock{} }\nfunc CheckIf() string {\n\tif os := mock(); os.Ready() {\n\t\t_ = os.Getenv(\"SAFE\")\n\t}\n\treturn os.Getenv(\"REAL_SECRET\")\n}\n",
        ),
        (
            "pkg/for_leak.go",
            "package pkg\nimport \"os\"\nvar _ = os.Args\ntype Iter struct{ done bool }\nfunc (i *Iter) Getenv(k string) string { return k }\nfunc newIter() *Iter { return &Iter{} }\nfunc CheckFor() string {\n\tfor os := newIter(); !os.done; os.done = true {\n\t\t_ = os.Getenv(\"SAFE\")\n\t}\n\treturn os.Getenv(\"REAL_SECRET\")\n}\n",
        ),
        (
            "pkg/switch_safe.go",
            "package pkg\nimport \"os\"\nvar _ = os.Args\ntype EnvReader interface{ Getenv(string) string }\nfunc SwitchSafe(v any, r EnvReader) string {\n\tswitch os := r; os != nil {\n\tcase true:\n\t\t_ = os.Getenv(\"A\")\n\t}\n\tswitch os := v.(type) {\n\tcase EnvReader:\n\t\treturn os.Getenv(\"B\")\n\t}\n\treturn \"\"\n}\n",
        ),
        (
            "pkg/switch_leak.go",
            "package pkg\nimport \"os\"\nvar _ = os.Args\ntype EnvReader interface{ Getenv(string) string }\nfunc SwitchLeak(v any) string {\n\tswitch os := v.(type) {\n\tcase EnvReader:\n\t\t_ = os.Getenv(\"SAFE\")\n\t}\n\treturn os.Getenv(\"REAL_SECRET\")\n}\n",
        ),
    ];
    let (_repo, snap) = make_snap(&base, &head);
    let (_, _, res) = run_rule_checks(&snap, GO_SCOPE_RULES, Vec::new());
    let status = |id: &str| {
        &res.obligations
            .iter()
            .find(|o| o.obligation.rule_id == id)
            .expect(id)
            .obligation
            .status
    };

    for safe_id in ["GO-RANGE-SHADOW-SAFE", "GO-SWITCH-SHADOW-SAFE"] {
        assert!(
            matches!(
                status(safe_id),
                ObligationStatus::Unknown { reason_code, .. } if reason_code == "SCIP_INDEX_UNAVAILABLE"
            ),
            "{safe_id}: {:?}",
            status(safe_id)
        );
    }
    for viol_id in [
        "GO-RANGE-ITER-BEFORE-BIND",
        "GO-IF-INIT-NO-LEAK",
        "GO-FOR-INIT-NO-LEAK",
        "GO-SWITCH-INIT-NO-LEAK",
    ] {
        assert_eq!(
            status(viol_id),
            &ObligationStatus::Violated,
            "{viol_id}: {:?}",
            status(viol_id)
        );
    }
}

#[test]
fn multi_segment_wrapper_packages_do_not_false_positive_against_stdlib_rules() {
    use sych_adapters::architecture::scip_symbol_candidates;
    use sych_core::Language;
    use sych_core::rule_checks::symbol_matches;

    let go_wrapper = scip_symbol_candidates(
        Language::Go,
        "scip-go gomod example.com/project 0.1.0 `example.com/project/os`/Getenv().",
    );
    assert!(
        go_wrapper.contains(&"example.com/project/os.Getenv".to_owned())
            && !go_wrapper.contains(&"os.Getenv".to_owned()),
        "{go_wrapper:?}"
    );
    assert!(
        go_wrapper
            .iter()
            .any(|c| symbol_matches(c, &["**/os.Getenv".to_owned()]))
    );

    let ts_wrapper = scip_symbol_candidates(
        Language::Typescript,
        "scip-typescript npm . 0.0.0 `src/wrappers/child_process`/execSync().",
    );
    assert!(
        ts_wrapper.contains(&"src/wrappers/child_process.execSync".to_owned())
            && !ts_wrapper.contains(&"child_process.execSync".to_owned()),
        "{ts_wrapper:?}"
    );
    for c in &ts_wrapper {
        assert!(!symbol_matches(
            c,
            &[
                "child_process.execSync".to_owned(),
                "node:child_process.execSync".to_owned()
            ]
        ));
    }

    let ts_root_local = scip_symbol_candidates(
        Language::Typescript,
        "scip-typescript npm . 0.0.0 `child_process`/execSync().",
    );
    for c in &ts_root_local {
        assert!(
            !symbol_matches(c, &["node:child_process.execSync".to_owned()]),
            "repo-root child_process.ts must not match node:child_process.execSync: {c}"
        );
    }

    let py_wrapper = scip_symbol_candidates(
        Language::Python,
        "scip-python python myapp 0.1.0 `myapp.subprocess`/run().",
    );
    assert!(
        py_wrapper.contains(&"myapp.subprocess.run".to_owned())
            && !py_wrapper.contains(&"subprocess.run".to_owned()),
        "{py_wrapper:?}"
    );
}

#[test]
fn ast_wrapper_packages_and_bare_node_imports_match_accurately() {
    let (_repo, snap) = make_snap(
        &[
            ("pkg/app.go", "package pkg\n"),
            ("src/lib.rs", "pub fn ok() {}\n"),
            ("web/app.ts", "export const ok = 1;\n"),
        ],
        &[
            (
                "pkg/app.go",
                "package pkg\nimport safeos \"example.com/project/os\"\nfunc Read() string { return safeos.Getenv(\"K\") }\n",
            ),
            (
                "src/lib.rs",
                "use safe_rt::env;\npub fn read() -> String { env::var(\"K\") }\n",
            ),
            (
                "web/app.ts",
                "import { execSync } from 'child_process';\nexport function run() { return execSync('id'); }\n",
            ),
        ],
    );
    let rules = r#"
schema_version: 1
rules:
  - id: GO-WRAPPER-SAFE
    version: 1
    title: Go safeos wrapper does not violate os.Getenv
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: No stdlib os.Getenv.
    applies_to: { paths: ["pkg/app.go"] }
    check: { kind: forbid_symbol, languages: [go], symbols: ["os.Getenv"] }
  - id: RS-MOD-ALIAS-SAFE
    version: 1
    title: Rust module alias does not emit shortened env::var
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: No bare env::var.
    applies_to: { paths: ["src/lib.rs"] }
    check: { kind: forbid_symbol, languages: [rust], symbols: ["env::var"] }
  - id: TS-BARE-NODE-IMPORT-MATCHES-NODE-PREFIX
    version: 1
    title: Bare child_process import matches node:child_process.execSync
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: No node:child_process.execSync.
    applies_to: { paths: ["web/app.ts"] }
    check: { kind: forbid_symbol, languages: [typescript], symbols: ["node:child_process.execSync"] }
"#;
    let (_, _, res) = run_rule_checks(&snap, rules, Vec::new());
    let status = |id: &str| {
        &res.obligations
            .iter()
            .find(|o| o.obligation.rule_id == id)
            .expect(id)
            .obligation
            .status
    };
    assert_ne!(status("GO-WRAPPER-SAFE"), &ObligationStatus::Violated);
    assert_ne!(status("RS-MOD-ALIAS-SAFE"), &ObligationStatus::Violated);
    assert_eq!(
        status("TS-BARE-NODE-IMPORT-MATCHES-NODE-PREFIX"),
        &ObligationStatus::Violated
    );
}
