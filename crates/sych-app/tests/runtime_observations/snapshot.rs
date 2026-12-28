//! Golden JSON and Markdown snapshot fixtures for `#367` runtime observation reports.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::{env, fs};

use sych_app::{render, report_view};
use sych_core::config::PolicyDiff;
use sych_core::effects::EffectLedger;
use sych_core::runtime_obs::{
    CompareInput, DiffBounds, ObservationComparison, ObservationIdentity, ObservedEvent,
    RuntimeObservationReport, ScalarValue, ScenarioObservation, compare_observations,
};
use sych_core::{
    Coverage, EvidenceId, EvidenceManifest, ExecutionOutcome, ExternalInputManifest,
    GitHashAlgorithm, GitObjectId, PolicySnapshot, PolicySnapshotId, PolicySource, Provenance,
    Recommendation, Redactor, ResultId, ReviewLanguage, ReviewResult, RunId, SchemaVersion,
    ScopeManifest, SourceSide, SourceSnapshotId, Timestamp, UsageSummary, sha256,
};
use uuid::Uuid;

fn synthetic_order_total_report(
    side: SourceSide,
    commit: GitObjectId,
    total: i64,
    discount: bool,
) -> RuntimeObservationReport {
    let image =
        "alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc";
    RuntimeObservationReport {
        schema_version: SchemaVersion,
        identity: ObservationIdentity {
            commit_oid: commit,
            side,
            scenario_id: "checkout_order_total".into(),
            input_digest: sha256(b"checkout-order-total-input-v1"),
            profile_name: "checkout-obs".into(),
            runner_image_digest: image.into(),
            environment_digest: sha256(b"checkout-order-total-env-v1"),
            seed: Some("checkout-v1".into()),
        },
        observations: vec![ScenarioObservation {
            id: "order-1".into(),
            scalars: BTreeMap::from([
                ("currency".into(), ScalarValue::Text("USD".into())),
                ("discount_applied".into(), ScalarValue::Bool(discount)),
                ("order_total".into(), ScalarValue::Integer(total)),
            ]),
            events: vec![
                ObservedEvent {
                    name: "cart_priced".into(),
                    attributes: BTreeMap::from([("items".into(), ScalarValue::Integer(2))]),
                },
                ObservedEvent {
                    name: "order_created".into(),
                    attributes: BTreeMap::from([("total".into(), ScalarValue::Integer(total))]),
                },
            ],
            exit_code: Some(0),
            truncated: false,
            truncation_notes: Vec::new(),
        }],
        artifacts: Vec::new(),
        truncated: false,
        truncation_notes: Vec::new(),
    }
}

fn empty_report_with_comparison(cmp: ObservationComparison) -> render::Report {
    let snap_id = SourceSnapshotId(sha256(b"snapshot"));
    let policy_id = PolicySnapshotId(sha256(b"policy"));
    let ts = Timestamp::from_second(1_700_000_000).expect("ts");
    let external = ExternalInputManifest::freeze(&snap_id, &policy_id, &[], ts).expect("external");
    let ev_manifest = EvidenceManifest::freeze(&external, &[], ts).expect("manifest");
    let result = ReviewResult {
        schema_version: SchemaVersion,
        result_id: ResultId(Uuid::from_u128(10)),
        run_id: RunId(Uuid::from_u128(11)),
        review_revision: 1,
        parent_result_id: None,
        source_snapshot_id: snap_id,
        policy_snapshot_id: policy_id.clone(),
        evidence_manifest_id: ev_manifest.id,
        scope_manifest: ScopeManifest {
            revision: 1,
            units: Vec::new(),
            required_obligation_ids: Vec::new(),
            requested_profiles: Vec::new(),
            excluded: Vec::new(),
        },
        execution_outcome: ExecutionOutcome::PlanExecuted,
        coverage: Coverage::CompleteForScope,
        recommendation: Recommendation::NoBlockingFindingsInScope,
        findings: Vec::new(),
        obligations: Vec::new(),
        unresolved_questions: Vec::new(),
        excluded_or_unreviewed: Vec::new(),
        rejected_candidates: Vec::new(),
        unresolved_candidates: Vec::new(),
        blocked_by: Vec::new(),
        usage_summary: UsageSummary::default(),
        created_at: ts,
        provenance: Provenance {
            engine_version: "0.4.0+snapshot".into(),
            model_adapters: vec!["fake".into()],
        },
        language: ReviewLanguage::En,
        target: None,
        routing: None,
        project_history: None,
        project_review: None,
        kept_check_results: Vec::new(),
        requirements_check: None,
        revision_continuity: None,
    };
    render::Report {
        snapshot: None,
        diff_manifest: None,
        policy: PolicySnapshot {
            schema_version: SchemaVersion,
            id: policy_id,
            source: PolicySource::EngineDefaults,
            rules_hash: sha256(b"r"),
            config_hash: sha256(b"c"),
            authorization_policy_version: 1,
            created_at: ts,
        },
        policy_review: render::PolicyReview {
            schema_version: SchemaVersion,
            provenance: Vec::new(),
            diff: PolicyDiff::default(),
        },
        external_input_manifest: external,
        evidence_manifest: ev_manifest,
        evidence: Vec::new(),
        semantic_facts: Vec::new(),
        syntax_facts: Vec::new(),
        ci_facts: Vec::new(),
        ci_checks: Vec::new(),
        effect_ledger: EffectLedger::default(),
        lint_facts: Vec::new(),
        architecture_facts: Vec::new(),
        db_schema_facts: Vec::new(),
        error_contract_facts: None,
        deploy_context_facts: None,
        invariant_facts: None,
        runtime_comparisons: vec![cmp],
        runtime_decisions: Vec::new(),
        context_packets: Vec::new(),
        review_result: result,
    }
}

pub(super) fn assert_golden_snapshots() {
    let base_oid = GitObjectId::new(GitHashAlgorithm::Sha1, &"1".repeat(40)).expect("base oid");
    let head_oid = GitObjectId::new(GitHashAlgorithm::Sha1, &"2".repeat(40)).expect("head oid");
    let base_report = synthetic_order_total_report(SourceSide::DiffBase, base_oid, 900, true);
    let head_report = synthetic_order_total_report(SourceSide::Head, head_oid, 1000, false);
    let cmp = compare_observations(&CompareInput {
        base: Some(&base_report),
        head: Some(&head_report),
        base_evidence_id: Some(EvidenceId(Uuid::from_u128(1))),
        head_evidence_id: Some(EvidenceId(Uuid::from_u128(2))),
        extra_gaps: &[],
        bounds: &DiffBounds::default(),
        redactor: Redactor::builtin(),
    });

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let json_path = root.join("fixtures/runtime_observations/order-total-comparison.golden.json");
    let md_path = root.join("fixtures/runtime_observations/order-total-comparison.golden.md");

    let rendered_json = render::json(&cmp).expect("comparison json");
    let report = empty_report_with_comparison(cmp);
    let (view, _) = report_view::build(&report, root.as_path(), Redactor::builtin());
    let full_md = render::markdown(&report, &view);
    let section_start = full_md
        .find("## Runtime observations")
        .expect("runtime observations heading");
    let section_end = full_md[section_start..]
        .find("\n## Gaps")
        .map_or(full_md.len(), |i| section_start + i);
    let rendered_md = format!("{}\n", full_md[section_start..section_end].trim_end());

    if env::var_os("SYCH_BLESS").is_some() {
        fs::write(&json_path, &rendered_json).expect("write golden json");
        fs::write(&md_path, &rendered_md).expect("write golden md");
    }

    let expected_json = fs::read_to_string(&json_path).expect("golden json exists");
    let expected_md = fs::read_to_string(&md_path).expect("golden md exists");
    assert_eq!(
        rendered_json, expected_json,
        "golden comparison JSON mismatch"
    );
    assert_eq!(rendered_md, expected_md, "golden Markdown section mismatch");
}
