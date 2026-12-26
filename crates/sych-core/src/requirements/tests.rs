//! Unit tests for `#363` task requirements parsing, prompts, schema strictness, and validation.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use schemars::schema_for;

use crate::analysis::{Anchor, Context};
use crate::{
    CodeRef, DiffManifest, GitHashAlgorithm, GitObjectId, ReadError, Redactor, RepoPath,
    ReviewLanguage, SnapshotReader, SourceSide, SourceSnapshotId, SourceSpan, sha256,
};

use super::{
    MAX_REQUIREMENTS_CRITERIA, MAX_REQUIREMENTS_FILE_BYTES, REASON_BUDGET_EXHAUSTED,
    REASON_CONTEXT_TRUNCATED, REASON_UNVALIDATED_CITATION, RequirementItemDraft, RequirementStatus,
    RequirementsDraft, ValidationFlags, parse_requirements_markdown, requirements_prompt,
    validate_requirements_draft,
};

struct StubReader {
    files: BTreeMap<(SourceSide, String), String>,
}

impl SnapshotReader for StubReader {
    fn code_ref(
        &self,
        side: SourceSide,
        path: &RepoPath,
        start_line: u32,
        end_line: u32,
    ) -> Result<CodeRef, ReadError> {
        let text = self
            .files
            .get(&(side, path.as_str().to_owned()))
            .ok_or_else(|| ReadError::Unavailable(path.as_str().to_owned()))?;
        let line_count = u32::try_from(text.lines().count()).unwrap_or(0);
        if start_line == 0 || start_line > end_line || end_line > line_count {
            return Err(ReadError::LineRange {
                start: start_line,
                end: end_line,
                line_count,
            });
        }

        let slice: String = text
            .lines()
            .skip((start_line - 1) as usize)
            .take((end_line - start_line + 1) as usize)
            .collect::<Vec<_>>()
            .join("\n");
        let oid = "a".repeat(40);
        Ok(CodeRef {
            snapshot_id: SourceSnapshotId(sha256(b"snap")),
            side,
            path: path.clone(),
            blob_oid: GitObjectId::new(GitHashAlgorithm::Sha1, &oid).expect("oid"),
            start_line,
            end_line,
            content_sha256: sha256(slice.as_bytes()),
        })
    }

    fn read_span(&self, reference: &CodeRef) -> Result<SourceSpan, ReadError> {
        let text = self
            .files
            .get(&(reference.side, reference.path.as_str().to_owned()))
            .ok_or_else(|| ReadError::Unavailable(reference.path.as_str().to_owned()))?;
        let slice: String = text
            .lines()
            .skip((reference.start_line - 1) as usize)
            .take((reference.end_line - reference.start_line + 1) as usize)
            .collect::<Vec<_>>()
            .join("\n");
        Ok(SourceSpan {
            reference: reference.clone(),
            text: slice,
        })
    }

    fn search(
        &self,
        _side: SourceSide,
        _literal: &str,
        _paths: &[RepoPath],
        _limit: usize,
    ) -> Result<Vec<CodeRef>, ReadError> {
        Ok(Vec::new())
    }

    fn diff(&self, snapshot: &SourceSnapshotId) -> Result<DiffManifest, ReadError> {
        Err(ReadError::UnknownSnapshot(snapshot.0.to_string()))
    }
}

#[test]
fn parses_checklists_and_numbered_criteria_with_line_ranges_and_ignores_code_fences() {
    let md = "\
# Task
- [ ] Reject quantity above 10
  with HTTP 400
- [x] Log order id
```markdown
- [ ] Not a real criterion inside code fence
```
1. Persist audit row
2) Verify UI badge color
";
    let doc = parse_requirements_markdown("task.md", md, Redactor::builtin()).expect("parsed");
    assert_eq!(doc.criteria.len(), 4);
    assert_eq!(doc.criteria[0].id, "REQ-1");
    assert_eq!(doc.criteria[0].source_lines.start, 2);
    assert_eq!(doc.criteria[0].source_lines.end, 3);
    assert_eq!(
        doc.criteria[0].text,
        "Reject quantity above 10 with HTTP 400"
    );
    assert_eq!(doc.criteria[1].id, "REQ-2");
    assert_eq!(doc.criteria[1].source_lines.start, 4);
    assert_eq!(doc.criteria[2].id, "REQ-3");
    assert_eq!(doc.criteria[2].source_lines.start, 8);
    assert_eq!(doc.criteria[3].id, "REQ-4");
    assert_eq!(doc.criteria[3].source_lines.start, 9);
    assert!(!doc.truncated);

    let edited = md.replace("above 10", "above 12");
    let doc2 =
        parse_requirements_markdown("task.md", &edited, Redactor::builtin()).expect("parsed2");
    assert_ne!(doc.document_sha256, doc2.document_sha256);
}

#[test]
fn redacts_secrets_before_truncation_and_enforces_caps() {
    let mut lines = String::new();
    for i in 1..=(MAX_REQUIREMENTS_CRITERIA + 5) {
        let _ = writeln!(
            lines,
            "- [ ] Criterion {i} with ghp_SecretToken1234567890abcdefghij"
        );
    }
    let doc = parse_requirements_markdown("big.md", &lines, Redactor::builtin()).expect("parsed");
    assert!(doc.truncated);
    assert_eq!(doc.criteria.len(), MAX_REQUIREMENTS_CRITERIA);
    assert_eq!(doc.total_criteria_found, MAX_REQUIREMENTS_CRITERIA + 5);
    assert!(
        doc.criteria.iter().all(|c| !c.text.contains("ghp_")),
        "secrets must be redacted before truncation"
    );

    let huge = "x".repeat(MAX_REQUIREMENTS_FILE_BYTES + 1);
    assert!(parse_requirements_markdown("huge.md", &huge, Redactor::builtin()).is_err());
}

#[test]
fn structured_output_schema_for_requirements_draft_is_strict() {
    let schema = schema_for!(RequirementsDraft);
    let json = serde_json::to_string(&schema).expect("json");
    assert!(json.contains("criterion_id"));
    assert!(json.contains("context_requests"));
    assert!(json.contains("additionalProperties"));
}

fn sample_validation_env() -> (StubReader, Context, super::RequirementsDocument) {
    let mut reader = StubReader {
        files: BTreeMap::new(),
    };
    let path: RepoPath = "src/orders.rs".parse().expect("path");
    reader.files.insert(
        (SourceSide::Head, "src/orders.rs".into()),
        "fn check(qty: u32) -> bool {\n    qty <= 10\n}\n".into(),
    );
    reader.files.insert(
        (SourceSide::DiffBase, "src/orders.rs".into()),
        "fn check(_qty: u32) -> bool {\n    true\n}\n".into(),
    );

    let mut ctx = Context::new(ReviewLanguage::En);
    let head_ref = reader
        .code_ref(SourceSide::Head, &path, 1, 3)
        .expect("head");
    let base_ref = reader
        .code_ref(SourceSide::DiffBase, &path, 1, 2)
        .expect("base");
    ctx.add_span(&head_ref, "changed", &reader);
    ctx.add_span(&base_ref, "base", &reader);

    let md =
        "- [ ] Reject qty > 10\n- [ ] Emit metric\n- [ ] Keep audit trail\n- [ ] Manual check\n";
    let doc = parse_requirements_markdown("task.md", md, Redactor::builtin()).expect("doc");
    (reader, ctx, doc)
}

#[test]
fn validator_enforces_head_citations_drops_unstated_criteria_and_handles_truncation() {
    let (reader, ctx, doc) = sample_validation_env();
    let prompt = requirements_prompt(&doc, &ctx);
    assert!(
        prompt.data[0]
            .label
            .contains(&doc.document_sha256.to_string())
    );

    let draft = RequirementsDraft {
        items: vec![
            RequirementItemDraft {
                criterion_id: "REQ-1".into(),
                status: RequirementStatus::Met,
                rationale: "Guard enforces qty <= 10".into(),
                anchors: vec![Anchor {
                    ref_id: "ref-1".into(),
                    start_line: 1,
                    end_line: 3,
                }],
                evidence_ids: Vec::new(),
                remaining_question: None,
                manual_reason: None,
            },
            RequirementItemDraft {
                criterion_id: "REQ-2".into(),
                status: RequirementStatus::Met,
                rationale: "Claimed metric".into(),
                anchors: vec![Anchor {
                    ref_id: "ref-99".into(),
                    start_line: 1,
                    end_line: 2,
                }],
                evidence_ids: Vec::new(),
                remaining_question: None,
                manual_reason: None,
            },
            RequirementItemDraft {
                criterion_id: "REQ-3".into(),
                status: RequirementStatus::Missing,
                rationale: "Not seen".into(),
                anchors: Vec::new(),
                evidence_ids: Vec::new(),
                remaining_question: None,
                manual_reason: None,
            },
            RequirementItemDraft {
                criterion_id: "REQ-999".into(),
                status: RequirementStatus::Missing,
                rationale: "Should have added extra docs".into(),
                anchors: Vec::new(),
                evidence_ids: Vec::new(),
                remaining_question: None,
                manual_reason: None,
            },
        ],
        context_requests: Vec::new(),
    };

    let report = validate_requirements_draft(
        &doc,
        Some(draft),
        &ctx,
        &reader,
        &ValidationFlags {
            context_truncated: true,
            budget_exhausted: false,
            model_unavailable: false,
            gaps: Vec::new(),
        },
        Redactor::builtin(),
    );

    assert_eq!(report.rows.len(), 4);
    assert_eq!(report.rows[0].status, RequirementStatus::Met);
    assert_eq!(report.rows[0].anchors.len(), 1);
    assert_eq!(report.rows[1].status, RequirementStatus::CheckManually);
    assert_eq!(
        report.rows[1].manual_reason.as_deref(),
        Some(REASON_UNVALIDATED_CITATION)
    );
    assert_eq!(report.rows[2].status, RequirementStatus::CheckManually);
    assert_eq!(
        report.rows[2].manual_reason.as_deref(),
        Some(REASON_CONTEXT_TRUNCATED)
    );
    assert_eq!(report.rows[3].criterion_id, "REQ-4");
    assert_eq!(report.rows[3].status, RequirementStatus::CheckManually);
    assert!(
        report
            .dropped_citations
            .iter()
            .any(|d| d.contains("REQ-999")),
        "{:?}",
        report.dropped_citations
    );
    assert!(
        report
            .dropped_citations
            .iter()
            .any(|d| d.contains("ref-99")),
        "{:?}",
        report.dropped_citations
    );
}

#[test]
fn validator_preserves_every_criterion_when_budget_is_exhausted() {
    let (reader, ctx, doc) = sample_validation_env();
    let exhausted = validate_requirements_draft(
        &doc,
        None,
        &ctx,
        &reader,
        &ValidationFlags {
            context_truncated: false,
            budget_exhausted: true,
            model_unavailable: false,
            gaps: vec!["budget exhausted".into()],
        },
        Redactor::builtin(),
    );
    assert_eq!(exhausted.rows.len(), 4);
    assert!(exhausted.rows.iter().all(|r| {
        r.status == RequirementStatus::CheckManually
            && r.manual_reason.as_deref() == Some(REASON_BUDGET_EXHAUSTED)
    }));
}
