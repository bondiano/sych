//! Fixture-level contracts: old fixtures stay readable, versions are enforced,
//! canonical hashes and generated schemas are reproducible.

use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::{env, fs};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sych_core::api;
use sych_core::{
    Coverage, DecodeError, Evidence, FindingCategory, Lifecycle, ObligationStatus, PolicySnapshot,
    ReportView, ReviewResult, Severity, SnapshotHeadKind, SourceSnapshot, SuggestedChange,
    VerificationStatus, canonical_json, canonical_sha256, decode, schema,
};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixture(name: &str) -> String {
    fs::read_to_string(root().join("fixtures/core").join(name)).expect("fixture is readable")
}

fn round_trip<T: Serialize + DeserializeOwned + PartialEq + Debug>(name: &str) -> T {
    let value: T = decode(&fixture(name)).expect("v1 fixture decodes");
    let json = serde_json::to_string(&value).expect("serializes");
    assert_eq!(decode::<T>(&json).expect("re-decodes"), value, "{name}");
    value
}

#[test]
fn v1_fixtures_decode_and_round_trip() {
    round_trip::<SourceSnapshot>("v1/source-snapshot.json");
    round_trip::<PolicySnapshot>("v1/policy-snapshot.json");
    let evidence = round_trip::<Evidence>("v1/evidence.json");
    // Fields added with defaults must not break older documents that omit them.
    assert!(evidence.code_refs.is_empty() && evidence.limitations.is_empty());
    let result = round_trip::<ReviewResult>("v1/review-result.json");
    assert!(matches!(
        &result.obligations[1].status,
        ObligationStatus::Unknown { reason_code, .. } if reason_code == "SEMANTIC_PROVIDER_UNAVAILABLE"
    ));
}

#[test]
fn report_view_retains_partial_coverage_and_prioritizes_fixes_without_raw_replacements() {
    let mut result: ReviewResult = decode(&fixture("v1/review-result.json")).expect("result");
    let snapshot: SourceSnapshot = decode(&fixture("v1/source-snapshot.json")).expect("snapshot");
    let first = &mut result.findings[0];
    first.suggested_change = Some(SuggestedChange {
        code: first.anchors[0].clone(),
        replacement: "raw fixture replacement".into(),
    });
    let mut dismissed = first.clone();
    dismissed.title = "Critical dismissed".into();
    dismissed.severity = Severity::Critical;
    dismissed.lifecycle = Lifecycle::Dismissed;
    let mut defect = first.clone();
    defect.title = "Earlier high defect".into();
    defect.category = FindingCategory::Defect;
    let mut later = defect.clone();
    later.title = "Later high defect".into();
    later.anchors[0].path = "z.go".parse().expect("path");
    result.findings.extend([dismissed, later, defect]);

    let view = ReportView::from_result(&result, Some(&snapshot));
    assert_eq!(view.header.coverage, Coverage::Partial);
    assert_eq!(view.header.snapshot.as_ref(), Some(&snapshot));
    assert_eq!(view.header.counts[0].severity, Severity::Critical);
    assert_eq!(view.header.counts[1].category, FindingCategory::Defect);
    assert_eq!(view.header.counts[1].count, 2);
    assert_eq!(view.findings[0].lifecycle, Lifecycle::Dismissed);
    assert_eq!(view.findings[1].title, "Earlier high defect");
    assert_eq!(view.findings[2].title, "Later high defect");
    assert_eq!(
        view.findings[0].verification_status,
        VerificationStatus::Confirmed
    );
    assert!(view.findings[0].anchors[0].excerpt.is_none());
    assert_eq!(
        view.gaps.unknown_obligations[0].reason_code,
        "SEMANTIC_PROVIDER_UNAVAILABLE"
    );
    assert_eq!(view.gaps.paths[0].path.as_str(), "backend/gen/orders.pb.go");
    let encoded = serde_json::to_string(&view).expect("view JSON");
    assert!(!encoded.contains("raw fixture replacement"));
    assert_eq!(
        decode::<ReportView>(&encoded).expect("view round-trip"),
        view
    );
}

#[test]
fn uncommitted_provenance_preserves_the_existing_committed_snapshot_contract() {
    let json = fixture("v1/source-snapshot.json");
    let mut snapshot: SourceSnapshot = decode(&json).expect("legacy snapshot");
    assert_eq!(snapshot.head_kind, SnapshotHeadKind::Committed);
    let original: Value = serde_json::from_str(&json).expect("legacy JSON");
    assert_eq!(serde_json::to_value(&snapshot).expect("JSON"), original);

    let mut identity = original;
    let fields = identity.as_object_mut().expect("snapshot object");
    for key in ["schema_version", "id", "target_ref", "created_at"] {
        fields.remove(key);
    }
    let committed = snapshot.identity().expect("committed identity");
    assert_eq!(
        committed.0,
        canonical_sha256(&identity).expect("legacy identity")
    );

    snapshot.head_kind = SnapshotHeadKind::Staged;
    let staged = snapshot.identity().expect("staged identity");
    assert_ne!(committed, staged);
    let encoded = serde_json::to_string(&snapshot).expect("serialize staged");
    assert_eq!(
        decode::<SourceSnapshot>(&encoded).expect("decode staged"),
        snapshot
    );

    snapshot.head_kind = SnapshotHeadKind::Worktree;
    let worktree = snapshot.identity().expect("worktree identity");
    assert_ne!(worktree, committed);
    assert_ne!(worktree, staged);
}

#[test]
fn unknown_major_version_is_rejected_explicitly() {
    assert!(matches!(
        decode::<SourceSnapshot>(&fixture("source-snapshot-v2.json")),
        Err(DecodeError::UnsupportedVersion { found: 2 })
    ));
    let unversioned = fixture("v1/source-snapshot.json").replace("\"schema_version\": 1,", "");
    assert!(matches!(
        decode::<SourceSnapshot>(&unversioned),
        Err(DecodeError::MissingVersion)
    ));
}

#[test]
fn unknown_obligation_requires_reason_and_next_evidence() {
    let broken = fixture("v1/review-result.json")
        .replace("\"reason_code\": \"SEMANTIC_PROVIDER_UNAVAILABLE\",", "");
    assert!(matches!(
        decode::<ReviewResult>(&broken),
        Err(DecodeError::Invalid(_))
    ));
}

#[test]
fn canonical_hash_is_stable() {
    let result: ReviewResult = decode(&fixture("v1/review-result.json")).expect("decodes");
    let reordered: serde_json::Value =
        serde_json::from_str(&fixture("v1/review-result.json")).expect("json");
    assert_eq!(
        canonical_json(&result).expect("canonical"),
        canonical_json(&reordered).expect("canonical"),
    );
    assert_eq!(
        canonical_sha256(&result).expect("hash").to_string(),
        fixture("v1/review-result.sha256").trim(),
    );
}

/// Regenerate with `SYCH_BLESS=1 cargo test -p sych-core --test contracts` (`just schemas`).
#[test]
fn generated_schemas_match_committed() {
    let bless = env::var_os("SYCH_BLESS").is_some();
    for (stem, schema) in schema::document_schemas() {
        let path = root().join("schemas").join(format!("{stem}.schema.json"));
        let generated = serde_json::to_string_pretty(&schema).expect("schema serializes") + "\n";
        if bless {
            fs::write(&path, &generated).expect("schema is writable");
        } else {
            let committed = fs::read_to_string(&path).unwrap_or_default();
            assert!(
                committed == generated,
                "{} is stale; run `just schemas`",
                path.display()
            );
        }
    }
}

/// Every `$ref` of the `OpenAPI` document resolves inside it, so generators can read it.
#[test]
fn every_openapi_reference_resolves() {
    fn refs(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(o) => {
                if let Some(Value::String(r)) = o.get("$ref") {
                    out.push(r.clone());
                }

                o.values().for_each(|v| refs(v, out));
            }
            Value::Array(a) => a.iter().for_each(|v| refs(v, out)),
            _ => {}
        }
    }

    let doc = api::openapi();
    let mut found = Vec::new();
    refs(&doc, &mut found);
    assert!(!found.is_empty(), "{found:?}");
    for r in found {
        let target = r.strip_prefix('#').and_then(|p| doc.pointer(p));
        assert!(target.is_some(), "{r} does not resolve");
    }
}

/// Every `{name}` of a path template is a required path parameter of each of its operations.
#[test]
fn every_path_template_names_its_parameters() {
    let doc = api::openapi();
    let paths = doc["paths"].as_object().expect("paths");
    for (path, item) in paths {
        let names: Vec<&str> = path
            .split('/')
            .filter_map(|s| s.strip_prefix('{')?.strip_suffix('}'))
            .collect();
        for (method, operation) in item.as_object().expect("item") {
            for name in &names {
                let declared = operation["parameters"].as_array().is_some_and(|ps| {
                    ps.iter()
                        .any(|p| p["in"] == "path" && p["name"] == *name && p["required"] == true)
                });
                assert!(declared, "{method} {path} does not declare {{{name}}}");
            }
        }
    }
}

/// The `OpenAPI` description of `/v1`, generated from the same DTOs (`just schemas`).
#[test]
fn generated_openapi_matches_committed() {
    let path = root().join("schemas/openapi.json");
    let generated = serde_json::to_string_pretty(&api::openapi()).expect("openapi") + "\n";
    if env::var_os("SYCH_BLESS").is_some() {
        fs::write(&path, &generated).expect("openapi is writable");
    }

    let committed = fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == generated,
        "{} is stale; run `just schemas`",
        path.display()
    );
}

/// The JSON examples under `docs/examples` that document a schema: (example, JSON pointer to the
/// document in it, schema stem, `$defs` entry or the whole schema). A pointer ending in `/*`
/// checks every item of that array.
const EXAMPLES: &[(&str, &str, &str, Option<&str>)] = &[
    (
        "semantic/evidence-manifest.json",
        "",
        "evidence-manifest",
        None,
    ),
    ("semantic/evidence-semantic-head.json", "", "evidence", None),
    ("semantic/run-facts.json", "", "run-facts", None),
    (
        "context/packets-with-exclusions.json",
        "/*",
        "context-packets",
        Some("EvidencePacket"),
    ),
    (
        "local-review/review.json",
        "/snapshot",
        "source-snapshot",
        None,
    ),
    (
        "local-review/review.json",
        "/diff_manifest",
        "diff-manifest",
        None,
    ),
    (
        "local-review/review.json",
        "/policy",
        "policy-snapshot",
        None,
    ),
    (
        "local-review/review.json",
        "/external_input_manifest",
        "external-input-manifest",
        None,
    ),
    (
        "local-review/review.json",
        "/evidence_manifest",
        "evidence-manifest",
        None,
    ),
    ("local-review/review.json", "/evidence/*", "evidence", None),
    (
        "local-review/review.json",
        "/context_packets/*",
        "context-packets",
        Some("EvidencePacket"),
    ),
    (
        "local-review/review.json",
        "/review_result",
        "review-result",
        None,
    ),
];

/// JSON examples with no schema of their own: the `sych eval` summary.
const UNSCHEMED_EXAMPLES: &[&str] = &["local-review/eval-smoke.json"];

fn example(name: &str) -> Value {
    let raw =
        fs::read_to_string(root().join("docs/examples").join(name)).expect("example is readable");
    serde_json::from_str(&raw).expect("example is JSON")
}

fn validator(stem: &str, def: Option<&str>) -> jsonschema::Validator {
    let raw = fs::read_to_string(root().join("schemas").join(format!("{stem}.schema.json")))
        .expect("schema is readable");
    let mut schema: Value = serde_json::from_str(&raw).expect("schema is JSON");
    if let Some(def) = def {
        schema = serde_json::json!({
            "$schema": schema["$schema"],
            "$defs": schema["$defs"],
            "$ref": format!("#/$defs/{def}"),
        });
    }

    jsonschema::validator_for(&schema).expect("schema compiles")
}

/// Schema violations of the documents `pointer` selects in `example`, with their locations.
fn violations(example: &Value, pointer: &str, validator: &jsonschema::Validator) -> Vec<String> {
    let (pointer, each) = pointer
        .strip_suffix("/*")
        .map_or((pointer, false), |p| (p, true));
    let target = example.pointer(pointer).expect("pointer selects a value");
    let documents: Vec<&Value> = if each {
        target
            .as_array()
            .expect("pointer selects an array")
            .iter()
            .collect()
    } else {
        vec![target]
    };
    documents
        .into_iter()
        .flat_map(|document| validator.iter_errors(document))
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect()
}

#[test]
fn examples_follow_their_schemas() {
    let broken: Vec<String> = EXAMPLES
        .iter()
        .flat_map(|&(name, pointer, stem, def)| {
            violations(&example(name), pointer, &validator(stem, def))
                .into_iter()
                .map(move |v| format!("{name}{pointer} ({stem}.schema.json) {v}"))
        })
        .collect();
    assert!(broken.is_empty(), "{broken:#?}");
}

#[test]
fn every_json_example_is_checked_or_has_no_schema() {
    fn json_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).expect("examples directory is readable") {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                json_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "json") {
                out.push(path);
            }
        }
    }

    let dir = root().join("docs/examples");
    let mut found = Vec::new();
    json_files(&dir, &mut found);
    for path in found {
        let name = path
            .strip_prefix(&dir)
            .expect("under docs/examples")
            .to_string_lossy();
        let known = EXAMPLES.iter().any(|&(example, ..)| example == name)
            || UNSCHEMED_EXAMPLES.contains(&name.as_ref());
        assert!(known, "map docs/examples/{name} to its schema in EXAMPLES");
    }
}

#[test]
fn a_planted_schema_violation_is_reported() {
    let mut review = example("local-review/review.json");
    review["review_result"]["schema_version"] = "one".into();
    review["context_packets"][1]
        .as_object_mut()
        .expect("packet object")
        .remove("request");
    let result = violations(&review, "/review_result", &validator("review-result", None));
    assert!(
        result.iter().any(|v| v.starts_with("/schema_version: ")),
        "{result:?}"
    );
    let packets = violations(
        &review,
        "/context_packets/*",
        &validator("context-packets", Some("EvidencePacket")),
    );
    assert!(
        packets
            .iter()
            .any(|v| v.contains("\"request\" is a required property")),
        "{packets:?}"
    );
}
