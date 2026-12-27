use super::*;
use crate::scan::SECRET;
use crate::{
    CodeRef, Coverage, EvidenceManifestId, ExecutionOutcome, FindingCategory, FindingId,
    GitHashAlgorithm, Lifecycle, PathGap, PolicySnapshotId, Provenance, Recommendation, ResultId,
    ReviewLanguage, ReviewUnit, ReviewUnitId, SchemaVersion, ScopeManifest, Severity, SourceSide,
    SourceSnapshotId, Support, UsageSummary, derived_uuid, sha256,
};

fn oid() -> GitObjectId {
    GitObjectId::new(GitHashAlgorithm::Sha1, &"a".repeat(40)).expect("oid")
}

fn snap_id() -> SourceSnapshotId {
    SourceSnapshotId(sha256(b"snap"))
}

fn anchor(path: &str, line: u32) -> CodeRef {
    CodeRef {
        snapshot_id: snap_id(),
        side: SourceSide::Head,
        path: path.parse().expect("path"),
        blob_oid: oid(),
        start_line: line,
        end_line: line,
        content_sha256: sha256(b"line"),
    }
}

fn secret_finding(path: &str, line: u32, title: &str) -> Finding {
    let fp = sha256(format!("{SECRET}\0{path}").as_bytes());
    Finding {
        id: FindingId(derived_uuid(&["finding", SECRET, path])),
        category: FindingCategory::Defect,
        severity: Severity::High,
        support: Support::StaticTrace,
        title: title.into(),
        explanation: "secret".into(),
        triggering_conditions: Vec::new(),
        consequence: "leak".into(),
        anchors: vec![anchor(path, line)],
        evidence_ids: Vec::new(),
        rule_id: Some(SECRET.into()),
        obligation_ids: Vec::new(),
        suggested_action: "remove".into(),
        validation_expectation: "gone".into(),
        fingerprint: fp,
        predecessor_finding_id: None,
        lifecycle: Lifecycle::Open,
        scope: path.into(),
        limitations: Vec::new(),
        suggested_change: None,
        also: Vec::new(),
        proposed_by: Vec::new(),
        invariant: None,
        kept_check: None,
        revision_link: None,
    }
}

fn model_finding(path: &str, line: u32, key: &str) -> Finding {
    let fp = sha256(format!("model\0{key}").as_bytes());
    Finding {
        id: FindingId(derived_uuid(&["finding", "model", key])),
        category: FindingCategory::Defect,
        severity: Severity::Medium,
        support: Support::SemanticArgument,
        title: key.into(),
        explanation: "bug".into(),
        triggering_conditions: Vec::new(),
        consequence: "wrong".into(),
        anchors: vec![anchor(path, line)],
        evidence_ids: Vec::new(),
        rule_id: None,
        obligation_ids: Vec::new(),
        suggested_action: "fix".into(),
        validation_expectation: "test".into(),
        fingerprint: fp,
        predecessor_finding_id: None,
        lifecycle: Lifecycle::Open,
        scope: path.into(),
        limitations: Vec::new(),
        suggested_change: None,
        also: Vec::new(),
        proposed_by: Vec::new(),
        invariant: None,
        kept_check: None,
        revision_link: None,
    }
}

fn result(
    seed: &str,
    files: &[&str],
    findings: Vec<Finding>,
    excluded: Vec<(&str, &str)>,
    adapters: &[&str],
) -> ReviewResult {
    let gaps: Vec<PathGap> = excluded
        .into_iter()
        .map(|(path, reason)| PathGap {
            path: path.parse().expect("path"),
            reason: reason.into(),
        })
        .collect();
    let units = files
        .iter()
        .map(|path| ReviewUnit {
            id: ReviewUnitId(derived_uuid(&["unit", seed, path])),
            title: (*path).into(),
            paths: vec![path.parse().expect("path")],
            risk_hints: Vec::new(),
        })
        .collect();
    ReviewResult {
        schema_version: SchemaVersion,
        result_id: ResultId(derived_uuid(&["result", seed])),
        run_id: RunId(derived_uuid(&["run", seed])),
        review_revision: 1,
        parent_result_id: None,
        source_snapshot_id: snap_id(),
        policy_snapshot_id: PolicySnapshotId(sha256(b"policy")),
        evidence_manifest_id: EvidenceManifestId(derived_uuid(&["ev", seed])),
        scope_manifest: ScopeManifest {
            revision: 1,
            units,
            required_obligation_ids: Vec::new(),
            requested_profiles: Vec::new(),
            excluded: Vec::new(),
        },
        execution_outcome: ExecutionOutcome::PlanExecuted,
        coverage: if gaps.is_empty() {
            Coverage::CompleteForScope
        } else {
            Coverage::Partial
        },
        recommendation: Recommendation::AttentionRequired,
        findings,
        obligations: Vec::new(),
        unresolved_questions: Vec::new(),
        excluded_or_unreviewed: gaps,
        rejected_candidates: Vec::new(),
        unresolved_candidates: Vec::new(),
        blocked_by: Vec::new(),
        usage_summary: UsageSummary::default(),
        created_at: Timestamp::now(),
        provenance: Provenance {
            engine_version: "0.3.0".into(),
            model_adapters: adapters.iter().map(|s| (*s).to_owned()).collect(),
        },
        language: ReviewLanguage::En,
        target: None,
        routing: None,
        project_history: None,
        project_review: None,
        kept_check_results: Vec::new(),
        requirements_check: None,
        revision_continuity: None,
    }
}

#[test]
fn matches_by_fingerprint_into_new_remaining_and_fixed() {
    let stay_a = secret_finding("src/a.txt", 1, "stay a");
    let stay_b = secret_finding("src/b.txt", 2, "stay b");
    let fixed_c = secret_finding("src/c.txt", 3, "fixed c");
    let prev = result(
        "prev",
        &["src/a.txt", "src/b.txt", "src/c.txt"],
        vec![stay_a.clone(), stay_b.clone(), fixed_c.clone()],
        Vec::new(),
        &["fake"],
    );

    // Moving line numbers keeps the same fingerprint (`REMAINING`).
    let stay_a_moved = secret_finding("src/a.txt", 10, "stay a");
    let added_d = secret_finding("src/d.txt", 1, "new d");
    let curr = result(
        "curr",
        &["src/a.txt", "src/b.txt", "src/c.txt", "src/d.txt"],
        vec![stay_a_moved.clone(), stay_b, added_d.clone()],
        Vec::new(),
        &["fake"],
    );

    let history = compare(
        &RunCoverage {
            result: &curr,
            paths: Some(&[]),
            fixture_paths: &[],
            facts: None,
        },
        &RunCoverage {
            result: &prev,
            paths: Some(&[]),
            fixture_paths: &[],
            facts: None,
        },
        Some(oid()),
    );
    assert_eq!(
        history.counts,
        HistoryCounts {
            new: 1,
            remaining: 2,
            fixed: 1,
            not_comparable: 0,
        }
    );
    assert_eq!(history.new[0].fingerprint, added_d.fingerprint);
    assert_eq!(history.fixed[0].fingerprint, fixed_c.fingerprint);
    assert_eq!(history.status_of(&added_d), Some(HistoryStatus::New));
    assert_eq!(
        history.status_of(&stay_a_moved),
        Some(HistoryStatus::Remaining)
    );
}

#[test]
fn excluded_file_in_either_run_becomes_not_comparable() {
    let f_keep = secret_finding("src/keep.txt", 1, "keep");
    let f_excluded = secret_finding("src/gen.txt", 1, "was secret");
    let prev = result(
        "prev",
        &["src/keep.txt", "src/gen.txt"],
        vec![f_keep.clone(), f_excluded.clone()],
        vec![("src/unseen.txt", "BINARY")],
        &["fake"],
    );

    let f_now_seen = secret_finding("src/unseen.txt", 1, "now text secret");
    let curr = result(
        "curr",
        &["src/keep.txt", "src/gen.txt", "src/unseen.txt"],
        vec![f_keep, f_now_seen.clone()],
        vec![("src/gen.txt", "GENERATED")],
        &["fake"],
    );

    let history = compare(
        &RunCoverage {
            result: &curr,
            paths: Some(&[]),
            fixture_paths: &[],
            facts: None,
        },
        &RunCoverage {
            result: &prev,
            paths: Some(&[]),
            fixture_paths: &[],
            facts: None,
        },
        None,
    );
    assert_eq!(
        history.counts,
        HistoryCounts {
            new: 0,
            remaining: 1,
            fixed: 0,
            not_comparable: 2,
        }
    );
    assert_eq!(history.fixed, []);
    assert_eq!(history.new, []);
    assert_eq!(
        history.status_of(&f_now_seen),
        Some(HistoryStatus::NotComparable)
    );
    assert!(
        history
            .not_comparable
            .iter()
            .any(|e| e.fingerprint == f_excluded.fingerprint
                && e.reason.as_deref().is_some_and(|r| r.contains("GENERATED")))
    );
}

#[test]
fn path_filter_and_missing_models_keep_findings_not_comparable() {
    let prev_in = secret_finding("src/a.txt", 1, "in src");
    let prev_out = secret_finding("infra/b.txt", 1, "in infra");
    let prev_model = model_finding("src/lib.rs", 5, "logic bug");
    let prev = result(
        "prev",
        &["src/a.txt", "infra/b.txt", "src/lib.rs"],
        vec![prev_in, prev_out.clone(), prev_model.clone()],
        Vec::new(),
        &["openrouter"],
    );
    let curr = result(
        "curr",
        &["src/a.txt", "src/lib.rs"],
        Vec::new(),
        Vec::new(),
        &["fake"],
    );
    let curr_paths = vec!["src/**".to_owned()];

    let history = compare(
        &RunCoverage {
            result: &curr,
            paths: Some(&curr_paths),
            fixture_paths: &[],
            facts: None,
        },
        &RunCoverage {
            result: &prev,
            paths: Some(&[]),
            fixture_paths: &[],
            facts: None,
        },
        None,
    );
    // `src/a.txt` was fixed; `infra/b.txt` is outside `--path src/**`; `src/lib.rs` model
    // finding cannot be marked fixed by a `--models fake` run.
    assert_eq!(
        history.counts,
        HistoryCounts {
            new: 0,
            remaining: 0,
            fixed: 1,
            not_comparable: 2,
        }
    );
    assert!(
        history
            .not_comparable
            .iter()
            .any(|e| e.fingerprint == prev_out.fingerprint)
    );
    assert!(
        history
            .not_comparable
            .iter()
            .any(|e| e.fingerprint == prev_model.fingerprint)
    );
}

#[test]
fn secret_path_file_removed_is_fixed_not_excluded() {
    let mut dot_env = secret_finding(".env", 1, "A credentials file is committed");
    dot_env.anchors.clear();
    let prev = result(
        "prev",
        &[".env", "src/lib.rs"],
        vec![dot_env.clone()],
        vec![(".env", "SECRET_PATH")],
        &["fake"],
    );
    let curr = result("curr", &["src/lib.rs"], Vec::new(), Vec::new(), &["fake"]);

    let history = compare(
        &RunCoverage {
            result: &curr,
            paths: Some(&[]),
            fixture_paths: &[],
            facts: None,
        },
        &RunCoverage {
            result: &prev,
            paths: Some(&[]),
            fixture_paths: &[],
            facts: None,
        },
        None,
    );
    assert_eq!(history.counts.fixed, 1);
    assert_eq!(history.fixed[0].fingerprint, dot_env.fingerprint);
    assert_eq!(history.counts.not_comparable, 0);
}

#[test]
fn ruleless_static_trace_without_facts_stays_not_comparable_instead_of_guessing_tool() {
    let mut finding = secret_finding("src/app.py", 7, "A field is worked on outside its type");
    finding.rule_id = None;
    finding.support = Support::StaticTrace;
    let prev = result(
        "prev",
        &["src/app.py"],
        vec![finding],
        Vec::new(),
        &["fake"],
    );
    let curr = result("curr", &["src/app.py"], Vec::new(), Vec::new(), &["fake"]);

    let history = compare(
        &RunCoverage {
            result: &curr,
            paths: Some(&[]),
            fixture_paths: &[],
            facts: None,
        },
        &RunCoverage {
            result: &prev,
            paths: Some(&[]),
            fixture_paths: &[],
            facts: None,
        },
        None,
    );
    assert_eq!(history.counts.fixed, 0);
    assert_eq!(history.counts.not_comparable, 1);
    assert!(
        history.not_comparable[0]
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("facts expired")),
        "{:?}",
        history.not_comparable
    );
}
