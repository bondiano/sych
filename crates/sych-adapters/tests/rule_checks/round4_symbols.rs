//! Regression tests for Round 4 spec review findings (Fix 4 — `forbid_symbol`):
//! - Module- and block-scoped `use` aliases in Rust (including `super::*` and `super::alias`)
//!   and function/class-scoped imports in Python.
//! - Local variable, parameter, and hoisted declaration shadowing across Rust, Go, TypeScript,
//!   and Python without false positives, while still catching shadowed-initializer and outer uses.
//! - Suppressing AST alias expansion at positions SCIP resolved as non-import `local `, while
//!   preserving AST alias expansion for untyped import bindings SCIP emitted as `local `.
//! - Surfacing file-level `UNRESOLVED_IMPORT` (even when unchanged) and SCIP `unresolved_calls`
//!   in changed constructs as `UNKNOWN` (`SCIP_INDEX_PARTIAL`).

use std::collections::BTreeSet;
use std::path::Path;

use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::rule_checks;
use sych_core::architecture::Model;
use sych_core::rule_checks::ScipProject;
use sych_core::{BackendStatus, Language, ObligationStatus, Reduced};

use super::round4::{ScipOcc, encode_scip_index, occ};
use super::{common, run_rule_checks};

fn ready_empty_scip(language: Language, paths: &[&str]) -> ScipProject {
    ScipProject {
        language,
        project: String::new(),
        status: BackendStatus::Ready,
        limitations: Vec::new(),
        model: Some(Model::default()),
        indexed_paths: paths.iter().map(|s| (*s).to_owned()).collect(),
        unparsed: Vec::new(),
        unresolved: 0,
        unknowns: Vec::new(),
        symbol_uses: Vec::new(),
        local_positions: BTreeSet::new(),
        unresolved_calls: Vec::new(),
    }
}

fn status_of<'a>(reduced: &'a Reduced, id: &str) -> &'a ObligationStatus {
    &reduced
        .obligations
        .iter()
        .find(|o| o.obligation.rule_id == id)
        .expect(id)
        .obligation
        .status
}

const RUST_SCOPE_RULES: &str = r#"
schema_version: 1
rules:
  - id: SCOPED-CLEAN
    version: 1
    title: Sibling mod and inner block use do not leak
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: sec
    statement: No std::env::var in scoped.rs.
    applies_to: { paths: ["src/scoped.rs"] }
    check: { kind: forbid_symbol, languages: [rust], symbols: ["std::env::var"] }
  - id: SHADOW-CLEAN
    version: 1
    title: Parameter and local let shadow use alias
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: sec
    statement: No std::env::var in shadow.rs.
    applies_to: { paths: ["src/shadow.rs"] }
    check: { kind: forbid_symbol, languages: [rust], symbols: ["std::env::var"] }
  - id: SUPER-VIOLATED
    version: 1
    title: Child mod use super::env::var resolves outer alias
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: sec
    statement: No std::env::var in super_leak.rs.
    applies_to: { paths: ["src/super_leak.rs"] }
    check: { kind: forbid_symbol, languages: [rust], symbols: ["std::env::var"] }
  - id: INIT-VIOLATED
    version: 1
    title: Let initializer runs before local binding shadows alias
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: sec
    statement: No std::env::var in init_leak.rs.
    applies_to: { paths: ["src/init_leak.rs"] }
    check: { kind: forbid_symbol, languages: [rust], symbols: ["std::env::var"] }
"#;

#[test]
fn forbid_symbol_scopes_rust_use_aliases_and_respects_local_shadowing() {
    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(
        repo.path(),
        &[
            (
                "src/scoped.rs",
                "mod untouched {\n    use std::env::var;\n    pub fn old() -> Option<String> { var(\"LEGACY\").ok() }\n}\n\npub fn handler() -> usize {\n    1\n}\n",
            ),
            (
                "src/shadow.rs",
                "use std::env::var;\n\npub fn clean(var: fn(&str) -> usize) -> usize {\n    var(\"SAFE\")\n}\n",
            ),
            (
                "src/super_leak.rs",
                "use std::env;\n\nmod child {\n    use super::env::var;\n    pub fn read_it() -> usize { 1 }\n}\n",
            ),
            (
                "src/init_leak.rs",
                "use std::env::var;\n\npub fn read_init() -> usize {\n    1\n}\n",
            ),
        ],
        "base",
    );
    common::repo::commit(
        repo.path(),
        &[
            (
                "src/scoped.rs",
                "mod untouched {\n    use std::env::var;\n    pub fn old() -> Option<String> { var(\"LEGACY\").ok() }\n}\n\npub fn handler() -> usize {\n    if false {\n        use std::io::empty as var;\n        let _ = var();\n    }\n    fn var() -> usize { 2 }\n    var()\n}\n",
            ),
            (
                "src/shadow.rs",
                "use std::env::var;\n\npub fn clean(var: fn(&str) -> usize) -> usize {\n    let out = var(\"SAFE\");\n    let var = |_: &str| 3usize;\n    out + var(\"SAFE2\")\n}\n",
            ),
            (
                "src/super_leak.rs",
                "use std::env;\n\nmod child {\n    use super::env::var;\n    pub fn read_it() -> Option<String> { var(\"SECRET\").ok() }\n}\n",
            ),
            (
                "src/init_leak.rs",
                "use std::env::var;\n\npub fn read_init() -> Option<String> {\n    let var = var(\"SECRET\").ok();\n    var\n}\n",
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

    let (_, _, reduced) = run_rule_checks(
        &snap,
        RUST_SCOPE_RULES,
        vec![ready_empty_scip(
            Language::Rust,
            &[
                "src/scoped.rs",
                "src/shadow.rs",
                "src/super_leak.rs",
                "src/init_leak.rs",
            ],
        )],
    );
    assert_eq!(
        status_of(&reduced, "SCOPED-CLEAN"),
        &ObligationStatus::Supported
    );
    assert_eq!(
        status_of(&reduced, "SHADOW-CLEAN"),
        &ObligationStatus::Supported
    );
    assert_eq!(
        status_of(&reduced, "SUPER-VIOLATED"),
        &ObligationStatus::Violated
    );
    assert_eq!(
        status_of(&reduced, "INIT-VIOLATED"),
        &ObligationStatus::Violated
    );
}

const MULTI_SHADOW_RULES: &str = r#"
schema_version: 1
rules:
  - id: GO-SHADOW
    version: 1
    title: Go parameter shadows package name
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: sec
    statement: No os.Getenv in changed Go functions.
    applies_to: { paths: ["pkg/run.go"] }
    check: { kind: forbid_symbol, languages: [go], symbols: ["os.Getenv"] }
  - id: TS-SHADOW
    version: 1
    title: TS parameter and hoisted export function shadow forbidden names
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: No child_process.execSync or global eval in clean.ts.
    applies_to: { paths: ["web/clean.ts"] }
    check: { kind: forbid_symbol, languages: [typescript], symbols: ["child_process.execSync", "eval"] }
  - id: TS-FN-EXPR-NO-LEAK
    version: 1
    title: Named FunctionExpression does not hide outer eval call
    kind: invariant
    required: true
    severity_on_violation: critical
    owner: sec
    statement: No global eval in expr_fn.ts.
    applies_to: { paths: ["web/expr_fn.ts"] }
    check: { kind: forbid_symbol, languages: [typescript], symbols: ["eval"] }
  - id: PY-SHADOW-AND-SCOPED-IMPORT
    version: 1
    title: Python parameter shadows import and function-local import does not leak
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: sec
    statement: No os.getenv or subprocess.Popen in changed Python functions.
    applies_to: { paths: ["app/main.py"] }
    check: { kind: forbid_symbol, languages: [python], symbols: ["os.getenv", "subprocess.Popen"] }
"#;

#[test]
fn forbid_symbol_respects_shadowing_across_go_ts_and_python() {
    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(
        repo.path(),
        &[
            (
                "pkg/run.go",
                "package pkg\nimport \"os\"\ntype Fake struct{}\nfunc (Fake) Getenv(k string) string { return k }\nfunc Legacy() string { return os.Getenv(\"OLD\") }\nfunc Clean(os Fake) string { return \"\" }\n",
            ),
            (
                "web/clean.ts",
                "import { execSync as runCmd } from \"node:child_process\";\nexport function legacy() { runCmd(\"old\"); }\nexport function clean(runCmd: (s: string) => string): string { return \"\"; }\nexport function eval(s: string): string { return s; }\n",
            ),
            (
                "web/expr_fn.ts",
                "export function run(): unknown { return 1; }\n",
            ),
            (
                "app/main.py",
                "import os\n\ndef untouched():\n    from subprocess import Popen\n    return Popen\n\ndef clean(os):\n    return 1\n",
            ),
        ],
        "base",
    );
    common::repo::commit(
        repo.path(),
        &[
            (
                "pkg/run.go",
                "package pkg\nimport \"os\"\ntype Fake struct{}\nfunc (Fake) Getenv(k string) string { return k }\nfunc Legacy() string { return os.Getenv(\"OLD\") }\nfunc Clean(os Fake) string { return os.Getenv(\"SAFE\") }\n",
            ),
            (
                "web/clean.ts",
                "import { execSync as runCmd } from \"node:child_process\";\nexport function legacy() { runCmd(\"old\"); }\nexport function clean(runCmd: (s: string) => string): string { return runCmd(\"safe\") + eval(\"hoisted\"); }\nexport function eval(s: string): string { return s; }\n",
            ),
            (
                "web/expr_fn.ts",
                "export function run(): unknown {\n  const f = function eval() { return 1; };\n  return [f, eval(\"1 + 1\")];\n}\n",
            ),
            (
                "app/main.py",
                "import os\n\ndef untouched():\n    from subprocess import Popen\n    return Popen\n\ndef Popen():\n    return 2\n\ndef clean(os):\n    return os.getenv('SAFE') + Popen()\n",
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

    let (_, _, reduced) = run_rule_checks(
        &snap,
        MULTI_SHADOW_RULES,
        vec![
            ready_empty_scip(Language::Go, &["pkg/run.go"]),
            ready_empty_scip(Language::Typescript, &["web/clean.ts", "web/expr_fn.ts"]),
            ready_empty_scip(Language::Python, &["app/main.py"]),
        ],
    );
    assert_eq!(
        status_of(&reduced, "GO-SHADOW"),
        &ObligationStatus::Supported
    );
    assert_eq!(
        status_of(&reduced, "TS-SHADOW"),
        &ObligationStatus::Supported
    );
    assert_eq!(
        status_of(&reduced, "TS-FN-EXPR-NO-LEAK"),
        &ObligationStatus::Violated
    );
    assert_eq!(
        status_of(&reduced, "PY-SHADOW-AND-SCOPED-IMPORT"),
        &ObligationStatus::Supported
    );
}

fn build_scip_local_and_unresolved_projects(
    repo_root: &Path,
    snap: &LocalSnapshot,
) -> Vec<ScipProject> {
    let ts_index = encode_scip_index(&[
        (
            "web/untyped_import.ts",
            false,
            &[
                occ([0, 21, 27], "local 0", true),
                ScipOcc {
                    range: [2, 16, 22],
                    symbol: "scip-typescript npm fx 1.0.0 web/`untyped_import.ts`/handle().",
                    definition: true,
                    enclosing: Some([2, 0, 5, 1]),
                },
                occ([3, 2, 8], "local 0", false),
            ],
        ),
        (
            "web/local_override.ts",
            false,
            &[
                ScipOcc {
                    range: [2, 16, 22],
                    symbol: "scip-typescript npm fx 1.0.0 web/`local_override.ts`/handle().",
                    definition: true,
                    enclosing: Some([2, 0, 5, 1]),
                },
                occ([2, 23, 24], "local 1", true),
                occ([3, 2, 8], "local 1", false),
            ],
        ),
        (
            "web/unresolved_member.ts",
            false,
            &[
                occ([0, 12, 15], "local 0", true),
                ScipOcc {
                    range: [2, 16, 22],
                    symbol: "scip-typescript npm fx 1.0.0 web/`unresolved_member.ts`/handle().",
                    definition: true,
                    enclosing: Some([2, 0, 4, 1]),
                },
            ],
        ),
    ]);
    let ts_built = common::architecture::built(Language::Typescript, &ts_index, repo_root);
    let ts_proj = rule_checks::scip_project_from_built(
        snap,
        Language::Typescript,
        String::new(),
        ts_built,
        Vec::new(),
    );

    let py_index = encode_scip_index(&[(
        "app/star.py",
        false,
        &[ScipOcc {
            range: [2, 4, 10],
            symbol: "scip-python python fx 0 `app.star`/handle().",
            definition: true,
            enclosing: Some([2, 0, 4, 12]),
        }],
    )]);
    let py_built = common::architecture::built(Language::Python, &py_index, repo_root);
    let py_proj = rule_checks::scip_project_from_built(
        snap,
        Language::Python,
        String::new(),
        py_built,
        Vec::new(),
    );
    vec![ts_proj, py_proj]
}

const SCIP_LOCALS_AND_GAPS_RULES: &str = r#"
schema_version: 1
rules:
  - id: TS-IMPORT-LOCAL-KEPT
    version: 1
    title: Import-bound SCIP local does not suppress AST alias expansion
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: No child_process.execSync.
    applies_to: { paths: ["web/untyped_import.ts"] }
    check: { kind: forbid_symbol, languages: [typescript], symbols: ["child_process.execSync"] }
  - id: TS-SCIP-LOCAL-SUPPRESSED
    version: 1
    title: Non-import SCIP local position suppresses AST alias expansion
    kind: invariant
    required: true
    severity_on_violation: high
    owner: sec
    statement: No child_process.execSync.
    applies_to: { paths: ["web/local_override.ts"] }
    check: { kind: forbid_symbol, languages: [typescript], symbols: ["child_process.execSync"] }
  - id: TS-UNRESOLVED-MEMBER-GAP
    version: 1
    title: Unresolved member call on untyped TS import surfaces SCIP_INDEX_PARTIAL
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: sec
    statement: No child_process.execSync.
    applies_to: { paths: ["web/unresolved_member.ts"] }
    check: { kind: forbid_symbol, languages: [typescript], symbols: ["child_process.execSync"] }
  - id: PY-STAR-UNRESOLVED-GAP
    version: 1
    title: Unchanged Python star import and unresolved call surface SCIP_INDEX_PARTIAL
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: sec
    statement: No os.system in star.py.
    applies_to: { paths: ["app/star.py"] }
    check: { kind: forbid_symbol, languages: [python], symbols: ["os.system"] }
"#;

#[test]
fn forbid_symbol_suppresses_scip_locals_preserves_import_locals_and_surfaces_unresolved_gaps() {
    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(
        repo.path(),
        &[
            (
                "web/untyped_import.ts",
                "import { execSync as runCmd } from \"node:child_process\";\n\nexport function handle(): number {\n  return 1;\n}\n",
            ),
            (
                "web/local_override.ts",
                "import { execSync as runCmd } from \"node:child_process\";\n\nexport function handle(): number {\n  return 1;\n}\n",
            ),
            (
                "web/unresolved_member.ts",
                "import * as pkg from \"untyped-pkg\";\n\nexport function handle(): unknown {\n  return 1;\n}\n",
            ),
            (
                "app/star.py",
                "from unknown_third_party import *\n\ndef handle() -> int:\n    return 1\n",
            ),
        ],
        "base",
    );
    common::repo::commit(
        repo.path(),
        &[
            (
                "web/untyped_import.ts",
                "import { execSync as runCmd } from \"node:child_process\";\n\nexport function handle(): number {\n  runCmd(\"true\");\n  return 2;\n}\n",
            ),
            (
                "web/local_override.ts",
                "import { execSync as runCmd } from \"node:child_process\";\n\nexport function handle(): number {\n  runCmd(\"safe\");\n  return 2;\n}\n",
            ),
            (
                "web/unresolved_member.ts",
                "import * as pkg from \"untyped-pkg\";\n\nexport function handle(): unknown {\n  return pkg.mystery();\n}\n",
            ),
            (
                "app/star.py",
                "from unknown_third_party import *\n\ndef handle() -> int:\n    mystery_call()\n    return 2\n",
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

    let projects = build_scip_local_and_unresolved_projects(repo.path(), &snap);
    let (_, _, reduced) = run_rule_checks(&snap, SCIP_LOCALS_AND_GAPS_RULES, projects);
    assert_eq!(
        status_of(&reduced, "TS-IMPORT-LOCAL-KEPT"),
        &ObligationStatus::Violated
    );
    assert_eq!(
        status_of(&reduced, "TS-SCIP-LOCAL-SUPPRESSED"),
        &ObligationStatus::Supported
    );
    for id in ["TS-UNRESOLVED-MEMBER-GAP", "PY-STAR-UNRESOLVED-GAP"] {
        assert!(
            matches!(
                status_of(&reduced, id),
                ObligationStatus::Unknown { reason_code, .. } if reason_code == "SCIP_INDEX_PARTIAL"
            ),
            "{id}: {:?}",
            status_of(&reduced, id)
        );
    }
}
