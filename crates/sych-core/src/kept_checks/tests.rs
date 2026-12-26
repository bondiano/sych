use uuid::Uuid;

use std::slice::from_ref;

use crate::invariants::{
    FocusedTestSpec, InvariantDomain, InvariantLink, InvariantVerificationKind,
};
use crate::runtime_decision::{
    ComparisonPolicy, ExpectationViolation, InconclusiveReason, RuntimeDecision,
    RuntimeExpectation, RuntimeVerdict,
};
use crate::runtime_obs::ObservationIdentity;
use crate::{
    BindingKind, ChangeStatus, CodeRef, Completeness, ContentKind, DiffManifest, Evidence,
    EvidenceBinding, EvidenceId, EvidenceKind, FileChange, FileSide, Finding, FindingCategory,
    FindingId, GitHashAlgorithm, GitObjectId, KeptCheckId, Lifecycle, Producer, RepoPath, ResultId,
    RunId, SchemaVersion, Severity, SourceSide, SourceSnapshotId, Support, Timestamp, TrustClass,
    Validity, sha256,
};

use super::*;

fn oid(ch: char) -> GitObjectId {
    GitObjectId::new(GitHashAlgorithm::Sha1, &ch.to_string().repeat(40)).expect("oid")
}

fn sample_spec() -> FocusedTestSpec {
    FocusedTestSpec {
        name: "duplicate_event_idempotency".into(),
        domain: InvariantDomain::Idempotency,
        invariant_statement: "duplicate payment webhook must charge once".into(),
        setup: "seed order #42".into(),
        action: "deliver payment.succeeded twice".into(),
        expected_events: vec!["charge_created".into()],
        target_tests: vec!["test_duplicate_webhook".into()],
    }
}

fn sample_anchor(path: &str) -> CodeRef {
    CodeRef {
        snapshot_id: SourceSnapshotId(sha256(b"snap")),
        side: SourceSide::Head,
        path: path.parse::<RepoPath>().expect("path"),
        blob_oid: oid('a'),
        start_line: 10,
        end_line: 14,
        content_sha256: sha256(b"code"),
    }
}

fn sample_finding(
    support: Support,
    kind: InvariantVerificationKind,
    spec: Option<FocusedTestSpec>,
    ev_id: EvidenceId,
) -> Finding {
    Finding {
        id: FindingId(Uuid::from_u128(10)),
        category: FindingCategory::Defect,
        severity: Severity::High,
        support,
        title: "Duplicate webhook creates two charges".into(),
        explanation: "Missing idempotency check".into(),
        triggering_conditions: vec!["duplicate event".into()],
        consequence: "double charge".into(),
        anchors: vec![sample_anchor("src/payments/webhook.rs")],
        evidence_ids: vec![ev_id],
        rule_id: None,
        obligation_ids: Vec::new(),
        suggested_action: "dedup by event_id".into(),
        validation_expectation: "replay duplicate webhook".into(),
        fingerprint: sha256(b"fp-1"),
        predecessor_finding_id: None,
        lifecycle: Lifecycle::Open,
        scope: "src/payments/webhook.rs".into(),
        limitations: Vec::new(),
        suggested_change: None,
        also: Vec::new(),
        proposed_by: Vec::new(),
        invariant: Some(InvariantLink {
            domain: InvariantDomain::Idempotency,
            invariant_statement: "duplicate payment webhook must charge once".into(),
            invariant_sources: vec![sample_anchor("src/payments/types.rs")],
            affected_changes: vec![sample_anchor("src/payments/webhook.rs")],
            observable_mismatch: "2 charge_created events instead of 1".into(),
            verification_kind: kind,
            existing_tests: vec!["test_duplicate_webhook".into()],
            focused_test: spec,
        }),
        kept_check: None,
    }
}

fn sample_decision(verdict: RuntimeVerdict, ev_id: EvidenceId) -> RuntimeDecision {
    RuntimeDecision {
        schema_version: SchemaVersion,
        verdict,
        stopping_reason: "decided".into(),
        base_attempts: 2,
        head_attempts: 2,
        total_elapsed_ms: 40,
        compared_fields: vec!["payment.events".into()],
        violated_expectations: vec![ExpectationViolation {
            observation_id: "payment".into(),
            description: "event `charge_created` count must equal 1".into(),
            actual: "2".into(),
        }],
        comparison: None,
        masked_fields: Vec::new(),
        evidence_ids: vec![ev_id],
        base_identity: Some(ObservationIdentity {
            commit_oid: oid('1'),
            side: SourceSide::DiffBase,
            scenario_id: "duplicate-event".into(),
            input_digest: sha256(b"in"),
            profile_name: "idempotency-obs".into(),
            runner_image_digest: "alpine:3.20@sha256:0000000000000000000000000000000000000000000000000000000000000000".into(),
            environment_digest: sha256(b"env"),
            seed: Some("seed-1".into()),
        }),
        head_identity: Some(ObservationIdentity {
            commit_oid: oid('2'),
            side: SourceSide::Head,
            scenario_id: "duplicate-event".into(),
            input_digest: sha256(b"in"),
            profile_name: "idempotency-obs".into(),
            runner_image_digest: "alpine:3.20@sha256:0000000000000000000000000000000000000000000000000000000000000000".into(),
            environment_digest: sha256(b"env"),
            seed: Some("seed-1".into()),
        }),
    }
}

fn sample_evidence(ev_id: EvidenceId) -> Evidence {
    Evidence {
        schema_version: SchemaVersion,
        id: ev_id,
        kind: EvidenceKind::Test,
        source_snapshot_id: SourceSnapshotId(sha256(b"snap")),
        producer: Producer {
            name: "runtime_observation".into(),
            version: "alpine:3.20".into(),
            config_hash: None,
        },
        binding: EvidenceBinding {
            kind: BindingKind::Environment,
            head_oid: Some(oid('2')),
            target_tip_oid: Some(oid('1')),
            tested_oid: Some(oid('2')),
            environment_id: Some("execution:idempotency-obs".into()),
        },
        validity: Validity::Valid,
        completeness: Completeness::Partial,
        trust_class: TrustClass::DerivedLocal,
        artifact_sha256: sha256(b"art"),
        code_refs: Vec::new(),
        limitations: Vec::new(),
        observed_at: Timestamp::UNIX_EPOCH,
    }
}

#[test]
fn eligibility_accepts_confirmed_executed_regression_and_refuses_static_and_hypotheses() {
    let ev_id = EvidenceId(Uuid::from_u128(1));
    let ev = sample_evidence(ev_id);
    let decision = sample_decision(RuntimeVerdict::ConfirmedRegression, ev_id);
    let expectations = vec![RuntimeExpectation::EventCountEquals {
        observation_id: "payment".into(),
        event_name: "charge_created".into(),
        expected_count: 1,
    }];
    let finding = sample_finding(
        Support::ExecutedCounterexample,
        InvariantVerificationKind::ExecutedRegression,
        Some(sample_spec()),
        ev_id,
    );
    let eligible = eligibility(
        &finding,
        &EligibilityContext {
            decision: Some(&decision),
            evidence: from_ref(&ev),
            expectations: &expectations,
            policy: Some(&ComparisonPolicy::default()),
            fallback_profile: None,
            fallback_seed: None,
            typed_checks: None,
        },
    )
    .expect("confirmed executed regression is eligible");
    assert_eq!(eligible.profile_name, "idempotency-obs");
    assert_eq!(eligible.scope_paths, vec!["src/payments/webhook.rs"]);

    let static_finding = sample_finding(
        Support::StaticTrace,
        InvariantVerificationKind::StaticRegression,
        Some(sample_spec()),
        ev_id,
    );
    assert_eq!(
        eligibility(
            &static_finding,
            &EligibilityContext {
                decision: Some(&decision),
                evidence: from_ref(&ev),
                expectations: &expectations,
                policy: None,
                fallback_profile: None,
                fallback_seed: None,
                typed_checks: None,
            },
        ),
        Err(KeepRefusalReason::NotExecutedRegression)
    );

    let no_spec = sample_finding(
        Support::ExecutedCounterexample,
        InvariantVerificationKind::ExecutedRegression,
        None,
        ev_id,
    );
    assert_eq!(
        eligibility(
            &no_spec,
            &EligibilityContext {
                decision: Some(&decision),
                evidence: from_ref(&ev),
                expectations: &expectations,
                policy: None,
                fallback_profile: None,
                fallback_seed: None,
                typed_checks: None,
            },
        ),
        Err(KeepRefusalReason::MissingFocusedTest)
    );

    let pre_existing = sample_decision(RuntimeVerdict::PreExistingFailure, ev_id);
    assert_eq!(
        eligibility(
            &finding,
            &EligibilityContext {
                decision: Some(&pre_existing),
                evidence: &[ev],
                expectations: &expectations,
                policy: None,
                fallback_profile: None,
                fallback_seed: None,
                typed_checks: None,
            },
        ),
        Err(KeepRefusalReason::UnreproducedCounterexample)
    );
}

#[test]
fn canonical_dedup_key_scope_selection_and_classification_are_deterministic() {
    let scenario = KeptScenario {
        schema_version: SchemaVersion,
        focused_test: sample_spec(),
        expectations: Vec::new(),
        policy: ComparisonPolicy::default(),
        seed: Some("s1".into()),
        typed_checks: None,
    };
    let k1 = canonical_dedup_key(
        "prof",
        &scenario,
        &["src/b.rs".into(), "src/a.rs".into(), "src/a.rs".into()],
    );
    let k2 = canonical_dedup_key("prof", &scenario, &["src/a.rs".into(), "src/b.rs".into()]);
    assert_eq!(k1, k2);

    let make_check = |id: u128, state: KeptCheckState, paths: &[&str]| KeptCheck {
        schema_version: SchemaVersion,
        check_id: KeptCheckId(Uuid::from_u128(id)),
        repository_id: 1,
        access_scope: "gh/c/1".into(),
        dedup_key: k1.clone(),
        state,
        title: "dup event".into(),
        profile_name: "prof".into(),
        profile_image_digest:
            "alpine:3.20@sha256:0000000000000000000000000000000000000000000000000000000000000000"
                .into(),
        scenario: scenario.clone(),
        scope_paths: paths.iter().map(|s| (*s).to_owned()).collect(),
        source_change_id: Some(7),
        source_change_number: Some(42),
        source_head_oid: oid('2').to_string(),
        source_base_oid: oid('1').to_string(),
        source_run_id: RunId(Uuid::from_u128(2)),
        source_result_id: ResultId(Uuid::from_u128(3)),
        source_finding_id: FindingId(Uuid::from_u128(4)),
        source_fingerprint: sha256(b"fp"),
        created_by: "maintainer".into(),
        created_at: Timestamp::UNIX_EPOCH,
        retired_by: None,
        retired_reason: None,
        retired_at: None,
    };

    let checks = vec![
        make_check(1, KeptCheckState::Active, &["src/payments/**"]),
        make_check(2, KeptCheckState::Retired, &["src/payments/**"]),
        make_check(3, KeptCheckState::Active, &["src/unrelated/**"]),
    ];
    let manifest = DiffManifest {
        schema_version: SchemaVersion,
        method: "git".into(),
        diff_base: oid('1'),
        head: oid('2'),
        files: vec![FileChange {
            old: Some(FileSide {
                path: "src/payments/webhook.rs".parse::<RepoPath>().expect("p"),
                mode: "100644".into(),
                oid: oid('a'),
                content: ContentKind::Text,
                line_count: Some(1),
            }),
            new: Some(FileSide {
                path: "src/payments/handler.rs".parse::<RepoPath>().expect("p"),
                mode: "100644".into(),
                oid: oid('b'),
                content: ContentKind::Text,
                line_count: Some(1),
            }),
            status: ChangeStatus::Renamed,
            similarity: Some(90),
            generated: false,
            generated_claim: false,
            hunks: Vec::new(),
            limitations: Vec::new(),
        }],
        omissions: Vec::new(),
    };
    let selected = select_relevant_checks(&checks, &manifest);
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].check_id, KeptCheckId(Uuid::from_u128(1)));

    let ev_id = EvidenceId(Uuid::from_u128(9));
    assert_eq!(
        classify_replay_decision(&sample_decision(RuntimeVerdict::ConfirmedRegression, ev_id)),
        KeptCheckReplayStatus::ReintroducedRegression
    );
    assert_eq!(
        classify_replay_decision(&sample_decision(RuntimeVerdict::PreExistingFailure, ev_id)),
        KeptCheckReplayStatus::StaleBaseline
    );
    assert_eq!(
        classify_replay_decision(&sample_decision(RuntimeVerdict::StableEqual, ev_id)),
        KeptCheckReplayStatus::Passed
    );
    assert_eq!(
        classify_replay_decision(&sample_decision(RuntimeVerdict::FlakyHead, ev_id)),
        KeptCheckReplayStatus::Inconclusive {
            reason: KeptCheckInconclusiveReason::FlakyHead
        }
    );
    assert_eq!(
        classify_replay_decision(&sample_decision(
            RuntimeVerdict::Inconclusive {
                reason: InconclusiveReason::TimeLimitReached
            },
            ev_id
        )),
        KeptCheckReplayStatus::Inconclusive {
            reason: KeptCheckInconclusiveReason::TimeLimitReached
        }
    );

    let reintroduced = build_reintroduced_finding(
        selected[0],
        &sample_decision(RuntimeVerdict::ConfirmedRegression, ev_id),
        &SourceSnapshotId(sha256(b"snap")),
        &manifest,
        vec![ev_id],
    );
    assert_eq!(reintroduced.support, Support::ExecutedCounterexample);
    assert!(reintroduced.title.contains("PR #42"));
    assert!(
        reintroduced
            .explanation
            .contains(&selected[0].source_finding_id.to_string())
    );
    assert_eq!(
        reintroduced.kept_check.as_ref().map(|k| k.check_id),
        Some(selected[0].check_id)
    );
}
