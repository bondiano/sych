//! Core invariants validation and `ExecutedCounterexample` admissibility tests.

use std::fmt::Write as _;

use sych_core::analysis::{
    Anchor, BusinessInvariantOutput, CandidateVerdict, Context, InvariantCandidateDraft, Verdict,
    VerifyOutput, validate_invariants, validate_verdicts,
};
use sych_core::invariants::{FocusedTestSpec, InvariantDomain, InvariantVerificationKind};
use sych_core::{
    CiFacts, CiFormat, CiManifest, CiTest, CodeRef, ComparisonMode, DiffManifest, FindingCategory,
    GitHashAlgorithm, GitObjectId, ReadError, RepoPath, ReviewLanguage, SchemaVersion, Severity,
    SnapshotHeadKind, SnapshotReader, SourceSide, SourceSnapshot, SourceSnapshotId, SourceSpan,
    Support, TestStatus, Timestamp, VerificationStatus, sha256,
};

struct FakeReader;

impl SnapshotReader for FakeReader {
    fn code_ref(
        &self,
        side: SourceSide,
        path: &RepoPath,
        start_line: u32,
        end_line: u32,
    ) -> Result<CodeRef, ReadError> {
        let blob = GitObjectId::new(GitHashAlgorithm::Sha1, &"a".repeat(40)).expect("oid");
        let text = format!("{side:?}:{path}:{start_line}-{end_line}");
        Ok(CodeRef {
            snapshot_id: SourceSnapshotId(sha256(b"snap")),
            side,
            path: path.clone(),
            blob_oid: blob,
            start_line,
            end_line,
            content_sha256: sha256(text.as_bytes()),
        })
    }

    fn read_span(&self, code_ref: &CodeRef) -> Result<SourceSpan, ReadError> {
        let mut lines = String::new();
        for line in code_ref.start_line..=code_ref.end_line {
            let _ = writeln!(lines, "line {line}");
        }
        Ok(SourceSpan {
            reference: code_ref.clone(),
            text: lines,
        })
    }

    fn search(
        &self,
        _: SourceSide,
        _: &str,
        _: &[RepoPath],
        _: usize,
    ) -> Result<Vec<CodeRef>, ReadError> {
        Ok(Vec::new())
    }

    fn diff(&self, _: &SourceSnapshotId) -> Result<DiffManifest, ReadError> {
        Err(ReadError::Unavailable("unused in unit test".into()))
    }
}

fn snapshot() -> SourceSnapshot {
    let oid =
        |c: char| GitObjectId::new(GitHashAlgorithm::Sha1, &c.to_string().repeat(40)).expect("oid");
    SourceSnapshot {
        schema_version: SchemaVersion,
        id: SourceSnapshotId(sha256(b"snap")),
        repository: "local:test".into(),
        target_ref: Some("main".into()),
        head_ref: Some("feat".into()),
        target_tip: oid('1'),
        diff_base: oid('1'),
        head: oid('2'),
        head_kind: SnapshotHeadKind::Committed,
        comparison: ComparisonMode::MergeBase,
        project: None,
        source_manifest_hash: sha256(b"src"),
        diff_manifest_hash: sha256(b"diff"),
        created_at: Timestamp::now(),
    }
}

fn base_context() -> Context {
    let reader = FakeReader;
    let mut ctx = Context::new(ReviewLanguage::En);
    let src_path = "src/gateway.rs".parse().expect("path");
    let chg_path = "src/billing.rs".parse().expect("path");
    let src = reader
        .code_ref(SourceSide::Head, &src_path, 1, 10)
        .expect("src ref");
    let chg = reader
        .code_ref(SourceSide::Head, &chg_path, 1, 12)
        .expect("chg ref");
    ctx.add_span(&src, "invariant source", &reader);
    ctx.add_span(&chg, "affected change", &reader);
    ctx
}

fn draft(source: Vec<Anchor>, change: Vec<Anchor>) -> InvariantCandidateDraft {
    InvariantCandidateDraft {
        domain: InvariantDomain::Idempotency,
        invariant_statement: "charge must not run twice on timeout".into(),
        invariant_source_anchors: source,
        affected_change_anchors: change,
        observable_mismatch: "retry loop re-posts charge without an idempotency key".into(),
        conditions: vec!["gateway timeout after applying charge".into()],
        causal_chain: vec![
            "settle retries on Timeout".into(),
            "Gateway::charge posts without an idempotency header".into(),
        ],
        consequences: vec!["customer charged twice".into()],
        proposed_severity: Severity::High,
        refutation: "does Gateway::charge deduplicate by order_id?".into(),
        evidence_ids: Vec::new(),
        existing_test_refs: vec!["tests/billing.rs::test_settle".into()],
        focused_test: Some(FocusedTestSpec {
            name: "retry_does_not_double_charge".into(),
            domain: InvariantDomain::Idempotency,
            invariant_statement: "charge at most once".into(),
            setup: "mock gateway times out after applying charge".into(),
            action: "call settle(order_1, 500)".into(),
            expected_events: vec!["charge_once".into()],
            target_tests: vec!["test_settle".into()],
        }),
    }
}

fn verdict(support: Support, evidence_ids: Vec<String>) -> VerifyOutput {
    VerifyOutput {
        verdicts: vec![CandidateVerdict {
            candidate_id: "cand-1".into(),
            verdict: Verdict::Confirmed,
            category: FindingCategory::Defect,
            severity: Severity::High,
            support,
            title: "Retry loop double-charges on timeout".into(),
            explanation: "Gateway::charge is non-idempotent and settle retries on Timeout.".into(),
            anchors: vec![
                Anchor {
                    ref_id: "ref-2".into(),
                    start_line: 3,
                    end_line: 8,
                },
                Anchor {
                    ref_id: "ref-1".into(),
                    start_line: 2,
                    end_line: 6,
                },
            ],
            evidence_ids,
            alternatives_checked: vec!["checked Gateway::charge for idempotency key".into()],
            suggested_action: "Pass an idempotency key header before retrying.".into(),
            validation_expectation: "Timed-out charge retries reuse the same key.".into(),
            limitations: Vec::new(),
            suggested_change: None,
            unverified_external_assumptions: Vec::new(),
            same_defect_as: None,
            prior_advice: None,
        }],
        context_requests: Vec::new(),
    }
}

fn isolated_ci(snap: &SourceSnapshot, failed: bool, runner: Option<&str>) -> CiFacts {
    CiFacts {
        schema_version: SchemaVersion,
        source_snapshot_id: snap.id.clone(),
        format: CiFormat::SychManifest,
        report: "focused.out".into(),
        manifest: Some(CiManifest {
            schema_version: SchemaVersion,
            job: "execution:invariant-focused".into(),
            tested_oid: snap.head.hex().to_owned(),
            toolchain: "alpine@sha256:00".into(),
            target: "docker".into(),
            features: Vec::new(),
            command: Some("/usr/local/bin/check".into()),
            config_sha256: None,
            environment: Some("isolated-docker".into()),
            job_url: None,
            target_tip_oid: None,
        }),
        diagnostics: Vec::new(),
        tests: vec![CiTest {
            name: "retry_does_not_double_charge".into(),
            suite: "assertion".into(),
            file: None,
            status: if failed {
                TestStatus::Failed
            } else {
                TestStatus::Passed
            },
            message: failed.then(|| "expected 1 charge, observed 2".into()),
        }],
        build_success: Some(true),
        limitations: if failed {
            vec![
                "BASE_DIFFERS: assertion/retry_does_not_double_charge is Passed on the diff base \
                 and Failed on the head"
                    .into(),
            ]
        } else {
            Vec::new()
        },
        coverage: Vec::new(),
        origin: None,
        terraform: None,
        runner: runner.map(str::to_owned),
        kubernetes: None,
        db_schema_snapshot: None,
        db_model_manifest: None,
        side: None,
        runtime_observations: None,
    }
}

fn sample_candidate(ctx: &Context) -> Vec<sych_core::Candidate> {
    let reader = FakeReader;
    let src = vec![Anchor {
        ref_id: "ref-1".into(),
        start_line: 2,
        end_line: 6,
    }];
    let chg = vec![Anchor {
        ref_id: "ref-2".into(),
        start_line: 3,
        end_line: 8,
    }];
    validate_invariants(
        BusinessInvariantOutput {
            candidates: vec![draft(src, chg)],
            context_requests: Vec::new(),
            unresolved_questions: Vec::new(),
        },
        "inv",
        ctx,
        &reader,
    )
    .candidates
}

#[test]
fn invariant_validation_requires_both_source_and_affected_change_anchors() {
    let reader = FakeReader;
    let ctx = base_context();
    let src = vec![Anchor {
        ref_id: "ref-1".into(),
        start_line: 2,
        end_line: 6,
    }];
    let chg = vec![Anchor {
        ref_id: "ref-2".into(),
        start_line: 3,
        end_line: 8,
    }];

    let out = BusinessInvariantOutput {
        candidates: vec![
            draft(src.clone(), chg.clone()),
            draft(Vec::new(), chg),
            draft(src, Vec::new()),
        ],
        context_requests: Vec::new(),
        unresolved_questions: Vec::new(),
    };
    let discovered = validate_invariants(out, "business_invariant@1", &ctx, &reader);
    assert_eq!(discovered.candidates.len(), 1);
    assert_eq!(discovered.rejected.len(), 2);
    assert!(
        discovered.rejected[0]
            .problems
            .iter()
            .any(|p| p.contains("INVARIANT_SOURCE_MISSING")),
        "{:?}",
        discovered.rejected[0].problems
    );
    assert!(
        discovered.rejected[1]
            .problems
            .iter()
            .any(|p| p.contains("AFFECTED_CHANGE_MISSING")),
        "{:?}",
        discovered.rejected[1].problems
    );
    let link = discovered.candidates[0]
        .invariant
        .as_ref()
        .expect("invariant link");
    assert_eq!(
        link.verification_kind,
        InvariantVerificationKind::Hypothesis
    );
    assert_eq!(link.invariant_sources.len(), 1);
    assert_eq!(link.affected_changes.len(), 1);
}

#[test]
fn executed_counterexample_is_rejected_without_isolated_failing_test() {
    let reader = FakeReader;
    let snap = snapshot();
    let ctx = base_context();
    let candidates = sample_candidate(&ctx);

    let v1 = validate_verdicts(
        &verdict(Support::ExecutedCounterexample, Vec::new()),
        candidates.clone(),
        &ctx,
        &reader,
        &[],
        &[],
        "unit-1",
    );
    assert!(v1.findings.is_empty(), "{:?}", v1.findings);
    assert_eq!(
        v1.candidates[0].verification_status,
        VerificationStatus::Unresolved
    );
    assert_eq!(
        v1.candidates[0]
            .invariant
            .as_ref()
            .expect("link")
            .verification_kind,
        InvariantVerificationKind::Hypothesis
    );
    assert!(
        v1.candidates[0]
            .limitations
            .iter()
            .any(|l| l.contains("nothing was executed")),
        "{:?}",
        v1.candidates[0].limitations
    );

    // AuthorClaim (non-isolated local import) or passing test cannot authorize ExecutedCounterexample.
    let mut author_ctx = base_context();
    let local_fail = isolated_ci(&snap, true, None);
    let local_ev = local_fail.to_evidence(&snap, Timestamp::now()).expect("ev");
    assert!(!author_ctx.add_executed_test_evidence(&local_ev, &local_fail));

    let mut pass_ctx = base_context();
    let isolated_pass = isolated_ci(&snap, false, Some("focused in alpine"));
    let pass_ev = isolated_pass
        .to_evidence(&snap, Timestamp::now())
        .expect("ev");
    assert!(!pass_ctx.add_executed_test_evidence(&pass_ev, &isolated_pass));

    // Static trace without execution confirms StaticRegression.
    let static_ok = validate_verdicts(
        &verdict(Support::StaticTrace, Vec::new()),
        candidates,
        &ctx,
        &reader,
        &[],
        &[],
        "unit-1",
    );
    assert_eq!(static_ok.findings.len(), 1);
    assert_eq!(
        static_ok.findings[0]
            .invariant
            .as_ref()
            .expect("link")
            .verification_kind,
        InvariantVerificationKind::StaticRegression
    );
}

#[test]
fn executed_counterexample_confirms_only_when_failing_isolated_evidence_is_cited() {
    let reader = FakeReader;
    let snap = snapshot();
    let mut exec_ctx = base_context();
    let candidates = sample_candidate(&exec_ctx);
    let isolated_fail = isolated_ci(&snap, true, Some("focused in alpine"));
    let fail_ev = isolated_fail
        .to_evidence(&snap, Timestamp::now())
        .expect("ev");
    assert!(exec_ctx.add_executed_test_evidence(&fail_ev, &isolated_fail));

    let uncited = validate_verdicts(
        &verdict(Support::ExecutedCounterexample, Vec::new()),
        candidates.clone(),
        &exec_ctx,
        &reader,
        &[],
        &[],
        "unit-1",
    );
    assert!(uncited.findings.is_empty(), "{:?}", uncited.findings);
    assert!(
        uncited.candidates[0]
            .limitations
            .iter()
            .any(|l| l.contains("EXECUTED_COUNTEREXAMPLE_UNGROUNDED")),
        "{:?}",
        uncited.candidates[0].limitations
    );

    let cited = validate_verdicts(
        &verdict(Support::ExecutedCounterexample, vec!["ev-1".into()]),
        candidates,
        &exec_ctx,
        &reader,
        &[],
        &[],
        "unit-1",
    );
    assert_eq!(cited.findings.len(), 1);
    assert_eq!(cited.findings[0].support, Support::ExecutedCounterexample);
    assert_eq!(
        cited.findings[0]
            .invariant
            .as_ref()
            .expect("link")
            .verification_kind,
        InvariantVerificationKind::ExecutedRegression
    );
}
