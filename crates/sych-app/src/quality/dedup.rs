//! Isolated deduplication stage evaluation (`sych eval measure --stage deduplication`):
//! exercises production `validate_verdicts` (`same_defect_as` duplicate absorption) and
//! `merge_overlapping` on versioned cases with zero model calls.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Instant;

use sych_adapters::git::LocalSnapshot;
use sych_core::analysis::{
    Anchor, CandidateVerdict, Context, Verdict, VerifyOutput, merge_overlapping, validate_verdicts,
};
use sych_core::eval_quality::{
    DeduplicationStageCase, DefectAttribution, ExpectedDefectRef, LossStage, SymbolicLocation,
};
use sych_core::{
    Candidate, CandidateId, CandidateOrigin, CandidateProvenance, CodeRef, Coverage, Finding,
    FindingCategory, Recommendation, RepoPath, ReviewLanguage, SourceSide, Support,
    VerificationStatus, derived_uuid,
};
use tempfile::TempDir;

use super::CaseDisposition;
use super::score::{FindingBrief, Measured, RunReport, correctness};
use super::stages::Losses;
use crate::args::Comparison;
use crate::eval::build_inline;
use crate::snapshot;

fn overlaps_sym(code_ref: &CodeRef, loc: &SymbolicLocation) -> bool {
    code_ref.side == loc.side
        && code_ref.path == loc.path
        && code_ref.start_line <= loc.end_line
        && loc.start_line <= code_ref.end_line
}

fn matches_expected(
    expected: &ExpectedDefectRef,
    category: FindingCategory,
    title: &str,
    explanation: &str,
    anchors: &[CodeRef],
) -> bool {
    if category != expected.category {
        return false;
    }

    let loc_match = anchors
        .iter()
        .any(|a| expected.locations.iter().any(|l| overlaps_sym(a, l)));
    if !loc_match {
        return false;
    }

    match &expected.required_phrase {
        Some(phrase) => title.contains(phrase) || explanation.contains(phrase),
        None => true,
    }
}

fn finding_matches_expected(finding: &Finding, expected: &ExpectedDefectRef) -> bool {
    if matches_expected(
        expected,
        finding.category,
        &finding.title,
        &finding.explanation,
        &finding.anchors,
    ) {
        return true;
    }

    finding.also.iter().any(|also| {
        matches_expected(
            expected,
            also.category,
            &also.title,
            &also.explanation,
            &also.anchors,
        )
    })
}

fn materialize_files(
    files: &BTreeMap<String, String>,
    dir: &Path,
) -> Result<LocalSnapshot, String> {
    let base: BTreeMap<String, String> = files
        .keys()
        .map(|k| (k.clone(), "// base placeholder\n".to_owned()))
        .collect();
    let head: BTreeMap<String, Option<String>> = files
        .iter()
        .map(|(k, v)| (k.clone(), Some(v.clone())))
        .collect();
    let repo_dir = dir.join("repo");
    fs::create_dir_all(&repo_dir).map_err(|e| e.to_string())?;
    build_inline(&repo_dir, &base, &head)?;
    snapshot::capture(&Comparison {
        repo: repo_dir,
        base: "target".into(),
        head: "HEAD".into(),
        diff_base: None,
        fork: false,
    })
    .map_err(|e| e.to_string())
}

/// Evaluates one [`DeduplicationStageCase`] through production `validate_verdicts` and
/// `merge_overlapping` with zero model calls.
pub(super) fn run_case(case: &DeduplicationStageCase, run: u32) -> RunReport {
    let started = Instant::now();
    let variant = if case.expected_defects.is_empty() {
        CaseDisposition::Safe
    } else {
        CaseDisposition::Unsafe
    };
    match evaluate(case) {
        Ok(mut measured) => {
            measured.duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            RunReport {
                id: case.case_id.clone(),
                language: case.language.clone(),
                variant,
                run,
                error: None,
                measured: Some(measured),
            }
        }
        Err(err) => RunReport {
            id: case.case_id.clone(),
            language: case.language.clone(),
            variant,
            run,
            error: Some(err),
            measured: None,
        },
    }
}

fn resolve_anchors(
    snap: &LocalSnapshot,
    path_refs: &BTreeMap<String, String>,
    candidate_id: &str,
    locs: &[SymbolicLocation],
) -> Result<(Vec<CodeRef>, Vec<Anchor>), String> {
    let mut resolved_refs = Vec::with_capacity(locs.len());
    let mut anchors = Vec::with_capacity(locs.len());
    for loc in locs {
        let code_ref = snap
            .code_ref(loc.side, &loc.path, loc.start_line, loc.end_line)
            .map_err(|e| {
                format!(
                    "candidate `{candidate_id}` anchor `{}:{}-{}`: {e}",
                    loc.path, loc.start_line, loc.end_line
                )
            })?;
        let ref_id = path_refs
            .get(loc.path.as_str())
            .ok_or_else(|| format!("path `{}` not in fixture files", loc.path))?
            .clone();
        anchors.push(Anchor {
            ref_id,
            start_line: loc.start_line,
            end_line: loc.end_line,
        });
        resolved_refs.push(code_ref);
    }
    Ok((resolved_refs, anchors))
}

fn build_inputs(
    case: &DeduplicationStageCase,
    snap: &LocalSnapshot,
    path_refs: &BTreeMap<String, String>,
) -> Result<(Vec<Candidate>, VerifyOutput), String> {
    let mut candidates = Vec::with_capacity(case.candidates.len());
    let mut verdicts = Vec::with_capacity(case.candidates.len());
    let id_map: BTreeMap<String, String> = case
        .candidates
        .iter()
        .enumerate()
        .map(|(idx, item)| (item.candidate_id.clone(), format!("cand-{}", idx + 1)))
        .collect();

    for (idx, item) in case.candidates.iter().enumerate() {
        let (resolved_refs, anchors) =
            resolve_anchors(snap, path_refs, &item.candidate_id, &item.anchors)?;

        let provenance = item.provenance_slot.map(|slot| CandidateProvenance {
            slot,
            profile: "dedup-stage".into(),
            model: None,
            attempt_id: None,
        });
        candidates.push(Candidate {
            id: CandidateId(derived_uuid(&[
                "dedup_stage",
                &case.case_id,
                &item.candidate_id,
                &idx.to_string(),
            ])),
            origin: CandidateOrigin::Model,
            category: item.category,
            proposed_severity: item.severity,
            claim: item.title.clone(),
            causal_chain: vec![item.explanation.clone()],
            anchors: resolved_refs,
            consequences: if item.consequence.is_empty() {
                Vec::new()
            } else {
                vec![item.consequence.clone()]
            },
            conditions: item.triggering_conditions.clone(),
            refutation: String::new(),
            evidence_ids: Vec::new(),
            obligation_ids: Vec::new(),
            preference_ids: Vec::new(),
            verification_status: VerificationStatus::Pending,
            limitations: Vec::new(),
            verdicts: Vec::new(),
            provenance,
            cluster_id: None,
            supporters: Vec::new(),
            pre_filter: None,
            invariant: None,
        });

        let mapped_same_as = item.same_defect_as.as_ref().map(|target| {
            id_map
                .get(target)
                .cloned()
                .unwrap_or_else(|| target.clone())
        });
        verdicts.push(CandidateVerdict {
            candidate_id: format!("cand-{}", idx + 1),
            verdict: Verdict::Confirmed,
            category: item.category,
            severity: item.severity,
            support: Support::SemanticArgument,
            title: item.title.clone(),
            explanation: item.explanation.clone(),
            anchors,
            evidence_ids: Vec::new(),
            alternatives_checked: Vec::new(),
            suggested_action: "fix".into(),
            validation_expectation: "verify".into(),
            limitations: Vec::new(),
            suggested_change: None,
            unverified_external_assumptions: Vec::new(),
            same_defect_as: mapped_same_as,
            prior_advice: None,
        });
    }

    Ok((
        candidates,
        VerifyOutput {
            verdicts,
            context_requests: Vec::new(),
        },
    ))
}

fn build_dedup_briefs(
    case: &DeduplicationStageCase,
    final_findings: &[Finding],
) -> Vec<FindingBrief> {
    final_findings
        .iter()
        .map(|f| {
            let matched_indices: Vec<usize> = case
                .expected_defects
                .iter()
                .enumerate()
                .filter(|(_, e)| finding_matches_expected(f, e))
                .map(|(i, _)| i)
                .collect();
            FindingBrief {
                category: f.category,
                title: f.title.clone(),
                at: f
                    .anchors
                    .iter()
                    .map(|a| format!("{}:{}-{}", a.path, a.start_line, a.end_line))
                    .collect(),
                labelled: !matched_indices.is_empty(),
                labels: matched_indices,
            }
        })
        .collect()
}

fn partition_dedup_defects(
    case: &DeduplicationStageCase,
    final_findings: &[Finding],
) -> (Vec<String>, Vec<DefectAttribution>) {
    let mut matched = Vec::new();
    let mut missed = Vec::new();
    for expected in &case.expected_defects {
        if final_findings
            .iter()
            .any(|f| finding_matches_expected(f, expected))
        {
            matched.push(expected.defect_id.clone());
        } else {
            missed.push(DefectAttribution {
                case_id: case.case_id.clone(),
                defect_id: expected.defect_id.clone(),
                stage: LossStage::DedupLost,
                detail: format!(
                    "expected defect `{}` was not traceable after validate_verdicts + merge_overlapping",
                    expected.defect_id
                ),
            });
        }
    }
    (matched, missed)
}

fn score_findings(
    case: &DeduplicationStageCase,
    final_findings: &[Finding],
    duplicate_collapsed: u32,
) -> Result<Measured, String> {
    let also_entries = u32::try_from(final_findings.iter().map(|f| f.also.len()).sum::<usize>())
        .unwrap_or(u32::MAX);
    let top_level_count = u32::try_from(final_findings.len()).unwrap_or(u32::MAX);
    let (matched_defect_ids, missed_defects) = partition_dedup_defects(case, final_findings);

    if top_level_count != case.expected_top_level_findings
        || duplicate_collapsed != case.expected_collapsed_duplicates
        || also_entries != case.expected_also_entries
    {
        return Err(format!(
            "case `{}` dedup invariant mismatch: top_level={} (expected {}), collapsed={} \
             (expected {}), also={} (expected {})",
            case.case_id,
            top_level_count,
            case.expected_top_level_findings,
            duplicate_collapsed,
            case.expected_collapsed_duplicates,
            also_entries,
            case.expected_also_entries,
        ));
    }

    let briefs = build_dedup_briefs(case, final_findings);
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let correctness_findings = count(
        final_findings
            .iter()
            .filter(|f| correctness(f.category))
            .count(),
    );
    let labelled_findings = count(
        briefs
            .iter()
            .filter(|b| correctness(b.category) && b.labelled)
            .count(),
    );
    let expected_findings = count(case.expected_defects.len());
    let matched_expected = count(matched_defect_ids.len());
    let dedup_lost = count(missed_defects.len());
    Ok(Measured {
        run_id: format!("dedup:{}", case.case_id),
        recommendation: if final_findings.is_empty() {
            Recommendation::NoBlockingFindingsInScope
        } else {
            Recommendation::AttentionRequired
        },
        coverage: Coverage::CompleteForScope,
        expected_findings,
        matched_expected,
        correctness_findings,
        labelled_findings,
        tolerated_findings: 0,
        overrated_nits: 0,
        nits: 0,
        expected_nits: 0,
        matched_nits: 0,
        obligations: Vec::new(),
        unknown_kept: None,
        labels: case
            .expected_defects
            .iter()
            .map(|e| e.defect_id.clone())
            .collect(),
        left_open: Vec::new(),
        findings: briefs,
        matched_defect_ids,
        missed_defects,
        model_attempts: 0,
        discovery_attempts: 0,
        verifier_attempts: 0,
        provider_errors: 0,
        duplicate_collapsed,
        distinct_defects_preserved: matched_expected,
        cost_known_micro_usd: 0,
        unknown_cost_attempts: 0,
        duration_ms: 0,
        verifier_dropped: 0,
        losses: Losses {
            dedup_lost,
            ..Losses::default()
        },
        context_limited: 0,
        unreviewed_paths: 0,
    })
}

fn evaluate(case: &DeduplicationStageCase) -> Result<Measured, String> {
    let dir = TempDir::new().map_err(|e| e.to_string())?;
    let snap = materialize_files(&case.files, dir.path())?;
    let mut context = Context::new(ReviewLanguage::En);
    let mut path_refs: BTreeMap<String, String> = BTreeMap::new();
    for (idx, (path, content)) in case.files.iter().enumerate() {
        let repo_path: RepoPath = path
            .parse()
            .map_err(|e| format!("invalid path `{path}`: {e}"))?;
        let lines = u32::try_from(content.lines().count().max(1)).unwrap_or(u32::MAX);
        let code_ref = snap
            .code_ref(SourceSide::Head, &repo_path, 1, lines)
            .map_err(|e| format!("cannot read `{path}`: {e}"))?;
        context.add_span(&code_ref, "deduplication stage fixture", &snap);
        path_refs.insert(path.clone(), format!("ref-{}", idx + 1));
    }

    let (candidates, output) = build_inputs(case, &snap, &path_refs)?;
    let verified = validate_verdicts(&output, candidates, &context, &snap, &[], &[], "eval-dedup");
    let confirmed_count = verified
        .candidates
        .iter()
        .filter(|c| c.verification_status == VerificationStatus::Confirmed)
        .count();
    let pre_overlap_count = verified.findings.len();
    let duplicate_collapsed =
        u32::try_from(confirmed_count.saturating_sub(pre_overlap_count)).unwrap_or(u32::MAX);
    let final_findings = merge_overlapping(verified.findings);
    score_findings(case, &final_findings, duplicate_collapsed)
}
