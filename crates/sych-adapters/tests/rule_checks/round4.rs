//! Regression tests for Round 4 Fix 1:
//! - `forbid_edge` direct imports and barrel re-exports (`pub use`, `use`, `export { ... } from`,
//!   `export * from`, `from ... import`, `import _ "..."`) evaluated as `from -> to` edges.

use std::fs;

use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::rule_checks;
use sych_core::architecture::forbidden_edges;
use sych_core::{Language, ObligationStatus};

use super::{common, run_rule_checks};

pub(super) struct ScipOcc<'a> {
    pub range: [u32; 3],
    pub symbol: &'a str,
    pub definition: bool,
    pub enclosing: Option<[u32; 4]>,
}

pub(super) const fn occ(range: [u32; 3], symbol: &str, definition: bool) -> ScipOcc<'_> {
    ScipOcc {
        range,
        symbol,
        definition,
        enclosing: None,
    }
}

pub(super) fn encode_scip_index(docs: &[(&str, bool, &[ScipOcc<'_>])]) -> Vec<u8> {
    fn varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let byte = u8::try_from(v & 0x7f).expect("7 bits");
            v >>= 7;
            if v == 0 {
                out.push(byte);
                break;
            }

            out.push(byte | 0x80);
        }
    }

    fn field_bytes(num: u32, payload: &[u8], out: &mut Vec<u8>) {
        varint(u64::from((num << 3) | 2), out);
        varint(payload.len() as u64, out);
        out.extend_from_slice(payload);
    }

    fn field_varint(num: u32, val: u64, out: &mut Vec<u8>) {
        varint(u64::from(num << 3), out);
        varint(val, out);
    }

    let mut index = Vec::new();
    for &(path, utf8, occs) in docs {
        let mut doc = Vec::new();
        field_bytes(1, path.as_bytes(), &mut doc);
        for item in occs {
            let mut ob = Vec::new();
            let mut packed = Vec::new();
            for &n in &item.range {
                varint(u64::from(n), &mut packed);
            }
            field_bytes(1, &packed, &mut ob);
            field_bytes(2, item.symbol.as_bytes(), &mut ob);
            if item.definition {
                field_varint(3, 1, &mut ob);
            }

            if let Some(enc) = item.enclosing {
                let mut enc_packed = Vec::new();
                for n in enc {
                    varint(u64::from(n), &mut enc_packed);
                }
                field_bytes(7, &enc_packed, &mut ob);
            }

            field_bytes(2, &ob, &mut doc);
        }
        if utf8 {
            field_varint(6, 1, &mut doc);
        }

        field_bytes(2, &doc, &mut index);
    }
    index
}

fn rust_barrel_scip_index() -> Vec<u8> {
    encode_scip_index(&[
        (
            "src/lib.rs",
            true,
            &[
                occ([0, 0, 1], "rust-analyzer cargo fx 0.1.0 lib/", true),
                occ([2, 8, 11], "rust-analyzer cargo fx 0.1.0 lib/api/", true),
                occ(
                    [3, 26, 34],
                    "rust-analyzer cargo fx 0.1.0 lib/infra/secret_a().",
                    false,
                ),
            ],
        ),
        (
            "src/barrel.rs",
            true,
            &[
                occ([0, 0, 1], "rust-analyzer cargo fx 0.1.0 lib/barrel/", true),
                occ(
                    [0, 23, 31],
                    "rust-analyzer cargo fx 0.1.0 lib/infra/secret_a().",
                    false,
                ),
                occ(
                    [0, 35, 40],
                    "rust-analyzer cargo fx 0.1.0 lib/barrel/pub_a().",
                    true,
                ),
                occ(
                    [0, 42, 50],
                    "rust-analyzer cargo fx 0.1.0 lib/infra/secret_b().",
                    false,
                ),
                occ(
                    [0, 54, 59],
                    "rust-analyzer cargo fx 0.1.0 lib/barrel/pub_b().",
                    true,
                ),
            ],
        ),
        (
            "src/app.rs",
            true,
            &[
                occ([0, 0, 1], "rust-analyzer cargo fx 0.1.0 lib/app/", true),
                occ(
                    [0, 19, 24],
                    "rust-analyzer cargo fx 0.1.0 lib/barrel/pub_b().",
                    false,
                ),
            ],
        ),
        (
            "src/infra.rs",
            true,
            &[
                occ([0, 0, 1], "rust-analyzer cargo fx 0.1.0 lib/infra/", true),
                occ(
                    [0, 7, 15],
                    "rust-analyzer cargo fx 0.1.0 lib/infra/secret_a().",
                    true,
                ),
                occ(
                    [1, 7, 15],
                    "rust-analyzer cargo fx 0.1.0 lib/infra/secret_b().",
                    true,
                ),
            ],
        ),
    ])
}

#[test]
fn forbid_edge_catches_rust_use_pub_use_inline_mod_and_multi_rename_barrels() {
    let repo = tempfile::tempdir().expect("repo");
    let files = [
        (
            "src/lib.rs",
            "pub mod barrel;\npub mod infra;\npub mod api {\n    pub use crate::infra::secret_a;\n}\n",
        ),
        (
            "src/barrel.rs",
            "pub use crate::infra::{secret_a as pub_a, secret_b as pub_b};\n",
        ),
        (
            "src/app.rs",
            "use crate::barrel::pub_b;\n\npub fn run() -> usize {\n    1\n}\n",
        ),
        (
            "src/infra.rs",
            "pub fn secret_a() {}\npub fn secret_b() {}\n",
        ),
    ];
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(repo.path(), &[("README.md", "base\n")], "base");
    common::repo::commit(repo.path(), &files, "head");

    let index = rust_barrel_scip_index();
    let built = common::architecture::built(Language::Rust, &index, repo.path());
    let inline_api_edges = forbidden_edges(
        &built.model,
        &["crate::api".into()],
        &["crate::infra".into()],
    );
    assert_eq!(inline_api_edges.len(), 1, "{inline_api_edges:?}");
    assert_eq!(inline_api_edges[0].path, "src/lib.rs");
    assert_eq!(inline_api_edges[0].line, 4);

    let unused_use_chain = forbidden_edges(
        &built.model,
        &["crate::app".into()],
        &["crate::infra".into()],
    );
    assert_eq!(unused_use_chain.len(), 1, "{unused_use_chain:?}");
    assert_eq!(unused_use_chain[0].path, "src/app.rs");
    assert_eq!(unused_use_chain[0].item, "secret_b");
    assert!(
        unused_use_chain[0]
            .involved_paths
            .contains(&"src/barrel.rs".to_owned())
    );
}

fn ts_star_barrel_scip_index() -> Vec<u8> {
    encode_scip_index(&[
        (
            "src/domain.ts",
            false,
            &[
                occ(
                    [0, 0, 1],
                    "scip-typescript npm fx 1.0.0 src/`domain.ts`/",
                    true,
                ),
                occ(
                    [0, 20, 30],
                    "scip-typescript npm fx 1.0.0 src/`barrel.ts`/",
                    false,
                ),
                occ(
                    [1, 17, 20],
                    "scip-typescript npm fx 1.0.0 src/`infra.ts`/raw().",
                    false,
                ),
            ],
        ),
        (
            "src/barrel.ts",
            false,
            &[
                occ(
                    [0, 0, 1],
                    "scip-typescript npm fx 1.0.0 src/`barrel.ts`/",
                    true,
                ),
                occ(
                    [1, 14, 23],
                    "scip-typescript npm fx 1.0.0 src/`infra.ts`/",
                    false,
                ),
            ],
        ),
        (
            "src/infra.ts",
            false,
            &[
                occ(
                    [0, 0, 1],
                    "scip-typescript npm fx 1.0.0 src/`infra.ts`/",
                    true,
                ),
                occ(
                    [0, 16, 19],
                    "scip-typescript npm fx 1.0.0 src/`infra.ts`/raw().",
                    true,
                ),
            ],
        ),
    ])
}

#[test]
fn forbid_edge_catches_ts_star_barrels_on_direct_and_untouched_callers() {
    let ts_repo = tempfile::tempdir().expect("ts repo");
    common::repo::git(ts_repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(
        ts_repo.path(),
        &[
            (
                "src/domain.ts",
                "import { raw } from \"./barrel\";\nexport const v = raw();\n",
            ),
            ("src/barrel.ts", "export const safe = 1;\n"),
            (
                "src/infra.ts",
                "export function raw(): number { return 1; }\n",
            ),
        ],
        "base",
    );
    common::repo::commit(
        ts_repo.path(),
        &[(
            "src/barrel.ts",
            "export const safe = 1;\nexport * from \"./infra\";\n",
        )],
        "head",
    );
    let ts_snap = LocalSnapshot::capture(&SnapshotRequest {
        repo: ts_repo.path(),
        base: "HEAD~1",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("ts snap");
    let ts_index = ts_star_barrel_scip_index();
    let ts_built = common::architecture::built(Language::Typescript, &ts_index, ts_repo.path());
    let ts_proj = rule_checks::scip_project_from_built(
        &ts_snap,
        Language::Typescript,
        String::new(),
        ts_built,
        Vec::new(),
    );
    let ts_rules = "schema_version: 1\nrules:\n  - id: TS-BARREL\n    version: 1\n    title: No barrel to infra\n    kind: invariant\n    required: true\n    severity_on_violation: high\n    owner: arch\n    statement: Barrel must not re-export infra.\n    check: { kind: forbid_edge, from: [\"src/barrel.ts\"], to: [\"src/infra.ts\"] }\n  - id: TS-DOMAIN\n    version: 1\n    title: No domain to infra\n    kind: invariant\n    required: true\n    severity_on_violation: high\n    owner: arch\n    statement: Domain must not depend on infra.\n    check: { kind: forbid_edge, from: [\"src/domain.ts\"], to: [\"src/infra.ts\"] }\n";
    let (_, _, ts_res) = run_rule_checks(&ts_snap, ts_rules, vec![ts_proj]);
    assert_eq!(
        ts_res.obligations[0].obligation.status,
        ObligationStatus::Violated
    );
    assert_eq!(
        ts_res.obligations[1].obligation.status,
        ObligationStatus::Violated
    );
}

#[test]
fn forbid_edge_catches_go_blank_imports_and_python_from_imports() {
    let go_dir = tempfile::tempdir().expect("go");
    fs::create_dir_all(go_dir.path().join("app")).expect("mkdir");
    fs::create_dir_all(go_dir.path().join("infra")).expect("mkdir");
    fs::write(
        go_dir.path().join("app/app.go"),
        "package app\n\nimport _ \"example.com/fx/infra\"\n",
    )
    .expect("write");
    fs::write(go_dir.path().join("infra/db.go"), "package infra\n").expect("write");
    let go_idx = encode_scip_index(&[
        (
            "app/app.go",
            true,
            &[
                occ(
                    [0, 8, 11],
                    "scip-go gomod example.com/fx . `example.com/fx/app`/",
                    true,
                ),
                occ(
                    [2, 9, 31],
                    "scip-go gomod example.com/fx . `example.com/fx/infra`/",
                    false,
                ),
            ],
        ),
        (
            "infra/db.go",
            true,
            &[occ(
                [0, 8, 13],
                "scip-go gomod example.com/fx . `example.com/fx/infra`/",
                true,
            )],
        ),
    ]);
    let go_built = common::architecture::built(Language::Go, &go_idx, go_dir.path());
    let go_edges = forbidden_edges(&go_built.model, &["app/**".into()], &["infra/**".into()]);
    assert_eq!(go_edges.len(), 1, "{go_edges:?}");
    assert_eq!(go_edges[0].path, "app/app.go");

    let py_dir = tempfile::tempdir().expect("py");
    fs::create_dir_all(py_dir.path().join("fx")).expect("mkdir");
    fs::write(py_dir.path().join("fx/app.py"), "from fx.infra import *\n").expect("write");
    fs::write(py_dir.path().join("fx/infra.py"), "X = 1\n").expect("write");
    let py_idx = encode_scip_index(&[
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
                    [0, 5, 13],
                    "scip-python python fx 0 `fx.infra`/__init__:",
                    false,
                ),
            ],
        ),
        (
            "fx/infra.py",
            false,
            &[occ(
                [0, 0, 1],
                "scip-python python fx 0 `fx.infra`/__init__:",
                true,
            )],
        ),
    ]);
    let py_built = common::architecture::built(Language::Python, &py_idx, py_dir.path());
    let py_edges = forbidden_edges(
        &py_built.model,
        &["fx/app.py".into()],
        &["fx/infra.py".into()],
    );
    assert_eq!(py_edges.len(), 1, "{py_edges:?}");
}
