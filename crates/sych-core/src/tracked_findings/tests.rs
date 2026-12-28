use std::slice;

use super::*;
use crate::{
    ChangeStatus, CodeRef, ContentKind, Coverage, EvidenceManifestId, ExecutionOutcome, FileChange,
    FileSide, FindingId, GitHashAlgorithm, GitObjectId, Obligation, ObligationId, PolicySnapshotId,
    Provenance, Recommendation, RepoPath, ResultId, ReviewLanguage, ReviewUnit, ReviewUnitId,
    RiskLevel, RunId, SchemaVersion, ScopeManifest, Severity, SourceSide, SourceSnapshotId,
    Support, Timestamp, UsageSummary, derived_uuid, sha256,
};

fn oid() -> GitObjectId {
    GitObjectId::new(GitHashAlgorithm::Sha1, &"1".repeat(40)).expect("oid")
}

fn snap_id() -> SourceSnapshotId {
    SourceSnapshotId(sha256(b"src"))
}

fn sample_result(coverage: Coverage, units: &[&str], adapters: &[&str]) -> ReviewResult {
    ReviewResult {
        schema_version: SchemaVersion,
        result_id: ResultId::new_v7(),
        run_id: RunId::new_v7(),
        parent_result_id: None,
        source_snapshot_id: snap_id(),
        policy_snapshot_id: PolicySnapshotId(sha256(b"pol")),
        evidence_manifest_id: EvidenceManifestId(derived_uuid(&["ev", "test"])),
        review_revision: 1,
        created_at: Timestamp::from_second(1_800_000_000).expect("ts"),
        coverage,
        execution_outcome: ExecutionOutcome::PlanExecuted,
        recommendation: Recommendation::NoBlockingFindingsInScope,
        blocked_by: Vec::new(),
        scope_manifest: ScopeManifest {
            revision: 1,
            required_obligation_ids: Vec::new(),
            requested_profiles: vec!["security".into()],
            units: units
                .iter()
                .enumerate()
                .map(|(i, p)| ReviewUnit {
                    id: ReviewUnitId(derived_uuid(&["u", &i.to_string(), p])),
                    title: (*p).into(),
                    paths: vec![p.parse::<RepoPath>().expect("path")],
                    risk_hints: Vec::new(),
                })
                .collect(),
            excluded: Vec::new(),
        },
        obligations: Vec::new(),
        findings: Vec::new(),
        rejected_candidates: Vec::new(),
        unresolved_candidates: Vec::new(),
        requirements_check: None,
        excluded_or_unreviewed: Vec::new(),
        unresolved_questions: Vec::new(),
        project_review: None,
        project_history: None,
        kept_check_results: Vec::new(),
        usage_summary: UsageSummary::default(),
        provenance: Provenance {
            engine_version: "0.1.0".into(),
            model_adapters: adapters.iter().map(|s| (*s).to_owned()).collect(),
        },
        language: ReviewLanguage::En,
        target: None,
        routing: None,
        revision_continuity: None,
    }
}

fn manifest_change(old: Option<&str>, new: Option<&str>, status: ChangeStatus) -> DiffManifest {
    let side = |p: &str| FileSide {
        path: p.parse::<RepoPath>().expect("path"),
        oid: oid(),
        mode: "100644".into(),
        content: ContentKind::Text,
        line_count: Some(20),
    };
    DiffManifest {
        schema_version: SchemaVersion,
        diff_base: oid(),
        head: oid(),
        method: "git-diff-tree".into(),
        files: vec![FileChange {
            old: old.map(side),
            new: new.map(side),
            status,
            similarity: None,
            generated: false,
            generated_claim: false,
            hunks: Vec::new(),
            limitations: Vec::new(),
        }],
        omissions: Vec::new(),
    }
}

fn prior_rule(rule_id: &str, version: Option<u32>, path: &str) -> TrackedPrior {
    TrackedPrior {
        id: 1,
        fingerprint: sha256(b"fp-1").to_string(),
        category: FindingCategory::RuleViolation,
        rule_id: Some(rule_id.into()),
        rule_version: version,
        path: Some(path.into()),
        proposed_fix_change_id: None,
    }
}

#[test]
fn merged_revision_matching_handles_prefixes_and_rejects_mismatch() {
    assert!(merged_revision_matches("abc123", "sha1:ABC123"));
    assert!(!merged_revision_matches("abc123", "def456"));
    assert!(!merged_revision_matches("", "abc123"));
}

#[test]
fn eligibility_rejects_dismissed_and_non_defect_categories() {
    let mut f = Finding {
        id: FindingId::new_v7(),
        fingerprint: sha256(b"fp"),
        category: FindingCategory::Defect,
        severity: Severity::High,
        support: Support::SemanticArgument,
        lifecycle: Lifecycle::Open,
        title: "bug".into(),
        explanation: "e".into(),
        consequence: "c".into(),
        triggering_conditions: Vec::new(),
        anchors: vec![CodeRef {
            snapshot_id: snap_id(),
            path: "src/a.rs".parse().expect("path"),
            blob_oid: oid(),
            start_line: 1,
            end_line: 2,
            side: SourceSide::Head,
            content_sha256: sha256(b"code"),
        }],
        scope: "src/a.rs".into(),
        evidence_ids: Vec::new(),
        rule_id: None,
        obligation_ids: Vec::new(),
        predecessor_finding_id: None,
        suggested_action: "fix".into(),
        validation_expectation: String::new(),
        limitations: Vec::new(),
        suggested_change: None,
        also: Vec::new(),
        proposed_by: Vec::new(),
        invariant: None,
        kept_check: None,
        revision_link: None,
    };
    assert!(eligible_for_tracking(&f, "OPEN"));
    assert!(!eligible_for_tracking(&f, "DISMISSED"));
    f.category = FindingCategory::Nit;
    assert!(!eligible_for_tracking(&f, "OPEN"));
    f.category = FindingCategory::RuleViolation;
    f.lifecycle = Lifecycle::Dismissed;
    assert!(!eligible_for_tracking(&f, "OPEN"));
}

fn supported_auth_result() -> ReviewResult {
    let mut res = sample_result(Coverage::CompleteForScope, &["src/auth.rs"], &["openai"]);
    res.obligations.push(Obligation {
        id: ObligationId(derived_uuid(&["ob", "1"])),
        rule_id: "AUTH-01".into(),
        rule_version: 1,
        question: "auth required?".into(),
        required: true,
        risk_level: RiskLevel::High,
        review_unit_ids: Vec::new(),
        code_refs: Vec::new(),
        applicability: Applicability::Applies,
        acceptance_criterion: "auth checked".into(),
        acceptable_evidence_kinds: Vec::new(),
        status: ObligationStatus::Supported,
        evidence_ids: Vec::new(),
        limitations: Vec::new(),
        waivers: Vec::new(),
        evaluation_mode: None,
    });
    res
}

#[test]
fn conservative_checks_block_resolution_with_visible_reasons() {
    let prior = prior_rule("AUTH-01", Some(1), "src/auth.rs");
    let facts = RunFacts::default();
    let v1 = BTreeMap::from([("AUTH-01".to_owned(), 1)]);
    let v2 = BTreeMap::from([("AUTH-01".to_owned(), 2)]);
    let touched = manifest_change(
        Some("src/auth.rs"),
        Some("src/auth.rs"),
        ChangeStatus::Modified,
    );
    let supported_res = supported_auth_result();

    let res = sample_result(Coverage::CompleteForScope, &["src/other.rs"], &["openai"]);
    let unrelated = manifest_change(
        Some("src/other.rs"),
        Some("src/other.rs"),
        ChangeStatus::Modified,
    );
    let (_, dec) = &reconcile_pr(slice::from_ref(&prior), &res, &unrelated, &facts, &v1, true)[0];
    assert!(matches!(
        dec,
        TrackedDecision::StillOpen {
            outcome: TrackedCheckOutcome::UnrelatedChange,
            ..
        }
    ));

    let (_, dec) = &reconcile_pr(
        slice::from_ref(&prior),
        &supported_res,
        &touched,
        &facts,
        &v2,
        true,
    )[0];
    assert!(matches!(
        dec,
        TrackedDecision::StillOpen {
            outcome: TrackedCheckOutcome::IncompatibleRuleVersion,
            ..
        }
    ));

    let mut partial = supported_res.clone();
    partial.coverage = Coverage::Partial;
    let (_, dec) = &reconcile_pr(
        slice::from_ref(&prior),
        &partial,
        &touched,
        &facts,
        &v1,
        true,
    )[0];
    assert!(matches!(
        dec,
        TrackedDecision::StillOpen {
            outcome: TrackedCheckOutcome::PartialReview,
            ..
        }
    ));

    let renamed = manifest_change(
        Some("src/auth.rs"),
        Some("src/auth_v2.rs"),
        ChangeStatus::Renamed,
    );
    let (_, dec) = &reconcile_pr(
        slice::from_ref(&prior),
        &supported_res,
        &renamed,
        &facts,
        &v1,
        true,
    )[0];
    assert!(matches!(
        dec,
        TrackedDecision::StillOpen {
            outcome: TrackedCheckOutcome::AmbiguousRename,
            ..
        }
    ));
}

#[test]
fn open_pr_is_provisional_and_merged_or_project_review_resolves() {
    let prior = prior_rule("AUTH-01", Some(1), "src/auth.rs");
    let facts = RunFacts::default();
    let v1 = BTreeMap::from([("AUTH-01".to_owned(), 1)]);
    let touched = manifest_change(
        Some("src/auth.rs"),
        Some("src/auth.rs"),
        ChangeStatus::Modified,
    );
    let supported_res = supported_auth_result();

    let (_, open_dec) = &reconcile_pr(
        slice::from_ref(&prior),
        &supported_res,
        &touched,
        &facts,
        &v1,
        false,
    )[0];
    assert!(matches!(open_dec, TrackedDecision::ProposedFix { .. }));
    let (_, merged_dec) = &reconcile_pr(
        slice::from_ref(&prior),
        &supported_res,
        &touched,
        &facts,
        &v1,
        true,
    )[0];
    assert!(matches!(merged_dec, TrackedDecision::Resolved { .. }));

    let cov = RunCoverage {
        result: &supported_res,
        paths: Some(&[]),
        fixture_paths: &[],
        facts: Some(&facts),
    };
    let (_, proj_dec) = &reconcile_project_review(&[prior], &cov, &v1)[0];
    assert!(matches!(proj_dec, TrackedDecision::Resolved { .. }));
}
