use std::collections::BTreeMap;

use crate::{
    EvidenceId, GitHashAlgorithm, GitObjectId, Redactor, SchemaVersion, SourceSide, sha256,
};
use uuid::Uuid;

use super::*;

fn oid(hex_digit: char) -> GitObjectId {
    GitObjectId::new(GitHashAlgorithm::Sha1, &hex_digit.to_string().repeat(40)).expect("oid")
}

fn identity(side: SourceSide, commit: GitObjectId) -> ObservationIdentity {
    ObservationIdentity {
        commit_oid: commit,
        side,
        scenario_id: "checkout_total".into(),
        input_digest: sha256(b"input-v1"),
        profile_name: "order-fixture".into(),
        runner_image_digest:
            "alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc"
                .into(),
        environment_digest: sha256(b"env-v1"),
        seed: Some("seed-42".into()),
    }
}

fn report(
    side: SourceSide,
    commit: GitObjectId,
    observations: Vec<ScenarioObservation>,
) -> RuntimeObservationReport {
    RuntimeObservationReport {
        schema_version: SchemaVersion,
        identity: identity(side, commit),
        observations,
        artifacts: Vec::new(),
        truncated: false,
        truncation_notes: Vec::new(),
    }
}

fn obs(id: &str, scalars: &[(&str, ScalarValue)], events: &[&str]) -> ScenarioObservation {
    ScenarioObservation {
        id: id.into(),
        scalars: scalars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect(),
        events: events
            .iter()
            .map(|name| ObservedEvent {
                name: (*name).to_owned(),
                attributes: BTreeMap::new(),
            })
            .collect(),
        exit_code: Some(0),
        truncated: false,
        truncation_notes: Vec::new(),
    }
}

#[test]
fn order_total_change_reports_field_values_and_distinct_commits_while_identical_is_empty() {
    let base_oid = oid('1');
    let head_oid = oid('2');
    let base_ev = EvidenceId(Uuid::from_u128(1));
    let head_ev = EvidenceId(Uuid::from_u128(2));

    let base = report(
        SourceSide::DiffBase,
        base_oid.clone(),
        vec![obs(
            "checkout",
            &[
                ("order_total", ScalarValue::Integer(900)),
                ("currency", ScalarValue::Text("USD".into())),
            ],
            &["cart_priced", "order_created"],
        )],
    );
    let head_changed = report(
        SourceSide::Head,
        head_oid.clone(),
        vec![obs(
            "checkout",
            &[
                ("order_total", ScalarValue::Integer(1000)),
                ("currency", ScalarValue::Text("USD".into())),
            ],
            &["cart_priced", "order_created"],
        )],
    );

    let cmp = compare_observations(&CompareInput {
        base: Some(&base),
        head: Some(&head_changed),
        base_evidence_id: Some(base_ev),
        head_evidence_id: Some(head_ev),
        extra_gaps: &[],
        bounds: &DiffBounds::default(),
        redactor: Redactor::builtin(),
    });
    assert_eq!(cmp.status, ObservationComparisonStatus::Changed);
    assert!(cmp.gaps.is_empty(), "{:?}", cmp.gaps);
    assert_eq!(
        cmp.base_identity.as_ref().map(|i| (&i.commit_oid, i.side)),
        Some((&base_oid, SourceSide::DiffBase))
    );
    assert_eq!(
        cmp.head_identity.as_ref().map(|i| (&i.commit_oid, i.side)),
        Some((&head_oid, SourceSide::Head))
    );
    assert_eq!(cmp.base_evidence_id, Some(base_ev));
    assert_eq!(cmp.head_evidence_id, Some(head_ev));
    assert_eq!(cmp.diffs.len(), 1);
    assert_eq!(
        cmp.diffs[0].scalar_diffs,
        vec![ScalarDiff::Changed {
            field: "order_total".into(),
            base: ScalarValue::Integer(900),
            head: ScalarValue::Integer(1000),
        }]
    );
    assert!(cmp.diffs[0].event_diff.is_none());

    let head_same = report(SourceSide::Head, head_oid, base.observations.clone());
    let identical = compare_observations(&CompareInput {
        base: Some(&base),
        head: Some(&head_same),
        base_evidence_id: Some(base_ev),
        head_evidence_id: Some(head_ev),
        extra_gaps: &[],
        bounds: &DiffBounds::default(),
        redactor: Redactor::builtin(),
    });
    assert_eq!(identical.status, ObservationComparisonStatus::Identical);
    assert_eq!(identical.diffs, Vec::new());
    assert_eq!(identical.gaps, Vec::new());
}

#[test]
fn reordered_events_produce_order_changed_diff() {
    let base = report(
        SourceSide::DiffBase,
        oid('a'),
        vec![obs("relay", &[], &["commit", "publish", "ack"])],
    );
    let head = report(
        SourceSide::Head,
        oid('b'),
        vec![obs("relay", &[], &["publish", "commit", "ack"])],
    );
    let cmp = compare_observations(&CompareInput {
        base: Some(&base),
        head: Some(&head),
        base_evidence_id: None,
        head_evidence_id: None,
        extra_gaps: &[],
        bounds: &DiffBounds::default(),
        redactor: Redactor::builtin(),
    });
    assert_eq!(cmp.status, ObservationComparisonStatus::Changed);
    let ev_diff = cmp.diffs[0].event_diff.as_ref().expect("event diff");
    assert_eq!(ev_diff.kind, EventDiffKind::OrderChanged);
    assert_eq!(ev_diff.first_divergent_index, 0);
    assert_eq!(ev_diff.base_len, 3);
    assert_eq!(ev_diff.head_len, 3);
}

#[test]
fn missing_observations_duplicate_ids_and_digest_mismatches_yield_specific_gaps() {
    let base = report(
        SourceSide::DiffBase,
        oid('1'),
        vec![
            obs("dup", &[("x", ScalarValue::Integer(1))], &[]),
            obs("dup", &[("x", ScalarValue::Integer(2))], &[]),
            obs("only_base", &[], &[]),
        ],
    );
    let head = report(
        SourceSide::Head,
        oid('2'),
        vec![
            obs("dup", &[("x", ScalarValue::Integer(1))], &[]),
            obs("only_head", &[], &[]),
        ],
    );
    let cmp = compare_observations(&CompareInput {
        base: Some(&base),
        head: Some(&head),
        base_evidence_id: None,
        head_evidence_id: None,
        extra_gaps: &[],
        bounds: &DiffBounds::default(),
        redactor: Redactor::builtin(),
    });
    assert_eq!(cmp.status, ObservationComparisonStatus::Incomplete);
    let codes: Vec<ComparisonGapCode> = cmp.gaps.iter().map(|g| g.code).collect();
    assert!(
        codes.contains(&ComparisonGapCode::DuplicateObservationId),
        "{codes:?}"
    );
    assert!(
        codes.contains(&ComparisonGapCode::MissingHeadObservation),
        "{codes:?}"
    );
    assert!(
        codes.contains(&ComparisonGapCode::MissingBaseObservation),
        "{codes:?}"
    );

    let mut mismatched_input = report(SourceSide::Head, oid('2'), vec![obs("a", &[], &[])]);
    mismatched_input.identity.input_digest = sha256(b"different-input");
    mismatched_input.identity.environment_digest = sha256(b"different-env");
    mismatched_input.identity.seed = Some("seed-99".into());
    let base_clean = report(SourceSide::DiffBase, oid('1'), vec![obs("a", &[], &[])]);
    let mismatch = compare_observations(&CompareInput {
        base: Some(&base_clean),
        head: Some(&mismatched_input),
        base_evidence_id: None,
        head_evidence_id: None,
        extra_gaps: &[],
        bounds: &DiffBounds::default(),
        redactor: Redactor::builtin(),
    });
    assert_eq!(mismatch.status, ObservationComparisonStatus::Incomplete);
    assert_eq!(mismatch.diffs, Vec::new());
    let mismatch_codes: Vec<ComparisonGapCode> = mismatch.gaps.iter().map(|g| g.code).collect();
    assert!(mismatch_codes.contains(&ComparisonGapCode::InputDigestMismatch));
    assert!(mismatch_codes.contains(&ComparisonGapCode::EnvironmentDigestMismatch));
    assert!(mismatch_codes.contains(&ComparisonGapCode::SeedMismatch));

    let wrong_side = report(SourceSide::Head, oid('1'), vec![obs("a", &[], &[])]);
    let side_err = compare_observations(&CompareInput {
        base: Some(&wrong_side),
        head: Some(&report(
            SourceSide::Head,
            oid('2'),
            vec![obs("a", &[], &[])],
        )),
        base_evidence_id: None,
        head_evidence_id: None,
        extra_gaps: &[],
        bounds: &DiffBounds::default(),
        redactor: Redactor::builtin(),
    });
    assert_eq!(side_err.status, ObservationComparisonStatus::Incomplete);
    assert_eq!(side_err.gaps[0].code, ComparisonGapCode::InvalidSideBinding);
}

#[test]
fn redaction_and_truncation_markers_protect_secrets_and_bound_diffs() {
    let base = report(
        SourceSide::DiffBase,
        oid('1'),
        vec![obs(
            "checkout",
            &[
                ("api_key", ScalarValue::Text("secret-before-12345".into())),
                (
                    "note",
                    ScalarValue::Text("ghp_0123456789abcdefABCDEF".into()),
                ),
                ("long", ScalarValue::Text("a".repeat(200))),
            ],
            &["e1", "e2", "e3"],
        )],
    );
    let head = report(
        SourceSide::Head,
        oid('2'),
        vec![obs(
            "checkout",
            &[
                ("api_key", ScalarValue::Text("secret-after-67890".into())),
                ("note", ScalarValue::Text("clean".into())),
                ("long", ScalarValue::Text("b".repeat(200))),
            ],
            &["e3", "e2", "e1"],
        )],
    );
    let cmp = compare_observations(&CompareInput {
        base: Some(&base),
        head: Some(&head),
        base_evidence_id: None,
        head_evidence_id: None,
        extra_gaps: &[],
        bounds: &DiffBounds {
            max_observations: 4,
            max_scalar_diffs: 2,
            max_events_preview: 2,
            max_value_bytes: 32,
        },
        redactor: Redactor::builtin(),
    });
    let json = serde_json::to_string(&cmp).expect("json");
    assert!(!json.contains("secret-before"), "{json}");
    assert!(!json.contains("secret-after"), "{json}");
    assert!(!json.contains("ghp_0123456789"), "{json}");
    assert!(cmp.truncated, "truncation must be marked explicitly");
    assert_ne!(cmp.diffs[0].truncation_notes, Vec::<String>::new());
}
