use std::fmt::Write as _;

use super::{
    Anchor, CandidateVerdict, PriorAdviceClaim, UNLINKED_PRIOR_PREFIX, Verdict, VerifyInputs,
    VerifyOutput, validate_with_prior,
};
use crate::analysis::Context;
use crate::analysis::history::PriorFindingSummary;
use crate::{
    Candidate, CandidateId, CandidateOrigin, CodeRef, DiffManifest, FindingCategory, FindingId,
    GitHashAlgorithm, GitObjectId, ReadError, RepoPath, ReviewLanguage, RevisionRelation, RunId,
    Severity, SnapshotReader, SourceSide, SourceSnapshotId, SourceSpan, Support,
    VerificationStatus, sha256,
};

struct FixedReader;

impl SnapshotReader for FixedReader {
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

fn candidate(category: FindingCategory, code_ref: CodeRef) -> Candidate {
    Candidate {
        id: CandidateId::new_v7(),
        origin: CandidateOrigin::Model,
        category,
        proposed_severity: Severity::Medium,
        claim: "claim".into(),
        causal_chain: vec!["step".into()],
        anchors: vec![code_ref],
        consequences: vec!["data loss".into()],
        conditions: vec!["outage".into()],
        refutation: "does caller guard?".into(),
        evidence_ids: Vec::new(),
        obligation_ids: Vec::new(),
        preference_ids: Vec::new(),
        verification_status: VerificationStatus::Pending,
        limitations: Vec::new(),
        verdicts: Vec::new(),
        provenance: None,
        cluster_id: None,
        supporters: Vec::new(),
        pre_filter: None,
        invariant: None,
    }
}

fn sample_verdict(
    candidate_id: &str,
    category: FindingCategory,
    severity: Severity,
    title: &str,
    prior_advice: PriorAdviceClaim,
) -> CandidateVerdict {
    CandidateVerdict {
        candidate_id: candidate_id.into(),
        verdict: Verdict::Confirmed,
        category,
        severity,
        support: Support::StaticTrace,
        title: title.into(),
        explanation: "explanation".into(),
        alternatives_checked: vec!["error path".into()],
        anchors: vec![Anchor {
            ref_id: "ref-1".into(),
            start_line: 1,
            end_line: 2,
        }],
        evidence_ids: Vec::new(),
        suggested_action: "return error".into(),
        validation_expectation: "unit test".into(),
        suggested_change: None,
        unverified_external_assumptions: Vec::new(),
        limitations: Vec::new(),
        same_defect_as: None,
        prior_advice: Some(prior_advice),
    }
}

#[test]
fn evaluate_confirmation_handles_drop_link_and_reject_reversal() {
    let reader = FixedReader;
    let mut context = Context::new(ReviewLanguage::En);
    let path: RepoPath = "src/sync.rs".parse().expect("path");
    let code_ref = reader
        .code_ref(SourceSide::Head, &path, 1, 4)
        .expect("code_ref");
    context.add_span(&code_ref, "sync", &reader);

    let prior_summary = PriorFindingSummary {
        suggestion_id: Some("rev1-aaaaaaaa".into()),
        finding_id: Some(FindingId::new_v7()),
        run_id: Some(RunId::new_v7()),
        review_revision: Some(1),
        fingerprint: Some(sha256(b"prior")),
        comment_id: Some("100".into()),
        comment_url: Some("https://github.com/acme/repo/pull/1#discussion_r100".into()),
        category: FindingCategory::Improvement,
        rule_id: None,
        path: "src/sync.rs".into(),
        start_line: Some(1),
        end_line: Some(2),
        title: "Return empty list".into(),
        suggested_action: "Return empty list".into(),
    };
    let prior = vec![("rev1-aaaaaaaa".to_owned(), &prior_summary)];

    let output = VerifyOutput {
        verdicts: vec![
            // DropLink: unknown suggestion ID on a DEFECT keeps the verified defect with a link note.
            sample_verdict(
                "cand-1",
                FindingCategory::Defect,
                Severity::Medium,
                "Sync deletes entries",
                PriorAdviceClaim {
                    relation: RevisionRelation::AdviceRegression,
                    prior_suggestion_id: Some("rev1-nonexistent".into()),
                    reason: "claimed link".into(),
                },
            ),
            // RejectReversal: empty reason on an IMPROVEMENT advice reversal rejects confirmation.
            sample_verdict(
                "cand-2",
                FindingCategory::Improvement,
                Severity::Low,
                "Undo earlier style",
                PriorAdviceClaim {
                    relation: RevisionRelation::AdviceRevision,
                    prior_suggestion_id: Some("rev1-aaaaaaaa".into()),
                    reason: String::new(),
                },
            ),
        ],
        context_requests: Vec::new(),
    };

    let verified = validate_with_prior(
        &output,
        vec![
            candidate(FindingCategory::Defect, code_ref.clone()),
            candidate(FindingCategory::Improvement, code_ref),
        ],
        &VerifyInputs {
            context: &context,
            reader: &reader,
            obligations: &[],
            scope: "unit-1",
            known: &[],
            prior_suggestions: &prior,
        },
    );

    assert_eq!(
        verified.candidates[0].verification_status,
        VerificationStatus::Confirmed
    );
    assert_eq!(verified.findings.len(), 1);
    assert!(verified.findings[0].revision_link.is_none());
    assert!(
        verified.findings[0]
            .limitations
            .iter()
            .any(|l| l.starts_with(UNLINKED_PRIOR_PREFIX))
    );

    assert_eq!(
        verified.candidates[1].verification_status,
        VerificationStatus::Unresolved
    );
    assert!(
        verified.candidates[1]
            .limitations
            .iter()
            .any(|l| l.contains("ADVICE_REVERSAL_WITHOUT_REASON"))
    );
}

#[test]
fn merge_overlapping_preserves_absorbed_executed_regression_invariant() {
    use super::merge_overlapping;
    use crate::invariants::{InvariantDomain, InvariantLink, InvariantVerificationKind};
    use crate::{EvidenceId, Finding, Lifecycle};

    let reader = FixedReader;
    let path: RepoPath = "src/sync.rs".parse().expect("path");
    let code_ref = reader
        .code_ref(SourceSide::Head, &path, 10, 14)
        .expect("code_ref");

    let base_finding =
        |severity: Severity, title: &str, invariant: Option<InvariantLink>| Finding {
            id: FindingId::new_v7(),
            category: FindingCategory::Defect,
            severity,
            title: title.into(),
            explanation: "expl".into(),
            triggering_conditions: Vec::new(),
            consequence: "conseq".into(),
            anchors: vec![code_ref.clone()],
            evidence_ids: vec![EvidenceId::new_v7()],
            support: Support::StaticTrace,
            rule_id: None,
            obligation_ids: Vec::new(),
            suggested_action: "fix".into(),
            validation_expectation: "test".into(),
            fingerprint: sha256(title.as_bytes()),
            predecessor_finding_id: None,
            lifecycle: Lifecycle::Open,
            scope: "unit".into(),
            limitations: Vec::new(),
            suggested_change: None,
            also: Vec::new(),
            proposed_by: Vec::new(),
            invariant,
            kept_check: None,
            revision_link: None,
        };

    let kept = base_finding(Severity::High, "high finding without invariant", None);
    let absorbed_inv = InvariantLink {
        domain: InvariantDomain::Idempotency,
        invariant_statement: "must not delete on outage".into(),
        invariant_sources: vec![code_ref.clone()],
        affected_changes: vec![code_ref.clone()],
        observable_mismatch: "deletes all rows".into(),
        verification_kind: InvariantVerificationKind::ExecutedRegression,
        existing_tests: Vec::new(),
        focused_test: None,
    };
    let absorbed = base_finding(
        Severity::Medium,
        "medium finding with executed regression",
        Some(absorbed_inv.clone()),
    );

    let merged = merge_overlapping(vec![absorbed, kept]);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].invariant, Some(absorbed_inv));
}
