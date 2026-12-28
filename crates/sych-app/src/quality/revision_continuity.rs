//! Isolated `#364` multi-revision continuity stage evaluation
//! (`sych eval measure --stage revision-continuity`):
//!
//! Runs paired multi-revision fixtures through the real production `with_prior_revision` prompt
//! builder, `ScriptedProvider`, and `validate_verdicts_with_prior` validator, verifying:
//! 1. Paired advice-regression attribution (harmless view vs destructive sync job).
//! 2. Grounded advice reversal vs ungrounded reversal rejection.
//! 3. Rejection of unknown, ambiguous, and foreign suggestion IDs while retaining independently
//!    verified defects.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use sych_adapters::git::LocalSnapshot;
use sych_core::analysis::{
    Context, HistoryRole, PriorFindingSummary, PriorRevisionContext, VerifyInputs, VerifyOutput,
    matched_prior_suggestions, prompts, validate_verdicts_with_prior, with_prior_revision,
};
use sych_core::eval_quality::{
    DefectAttribution, LossStage, PriorSuggestionFixture, RevisionContinuityStageCase,
    RevisionContinuityVariant,
};
use sych_core::model::{ModelProvider, ModelRequest};
use sych_core::{
    AttemptId, Candidate, CandidateId, CandidateOrigin, Coverage, Finding, FindingId,
    Recommendation, Redactor, RepoPath, ReviewLanguage, RevisionContinuityCounts, RunId,
    SourceSide, TaskId, VerificationStatus, sha256,
};
use tempfile::TempDir;

use super::CaseDisposition;
use super::score::{Measured, RunReport};
use super::scripted_provider::ScriptedProvider;
use super::stages::Losses;
use crate::args::Comparison;
use crate::eval::build_inline;
use crate::snapshot;
use crate::storage::block_on;

#[derive(Default)]
struct ScoreAcc {
    total_checks: u32,
    matched_checks: u32,
    matched_ids: Vec<String>,
    missed: Vec<DefectAttribution>,
    calls: u32,
    cost_micro_usd: u64,
}

/// Evaluates one paired [`RevisionContinuityStageCase`] through production prior-revision prompt
/// attachment and deterministic verdict/link validation.
pub(super) fn run_case(
    case: &RevisionContinuityStageCase,
    scripted: &Arc<ScriptedProvider>,
    run: u32,
) -> RunReport {
    scripted.reset_case();
    let started = Instant::now();
    match evaluate_case(case, scripted) {
        Ok(mut measured) => {
            measured.duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            RunReport {
                id: case.case_id.clone(),
                language: case.language.clone(),
                variant: CaseDisposition::Unsafe,
                run,
                error: None,
                measured: Some(measured),
            }
        }
        Err(err) => RunReport {
            id: case.case_id.clone(),
            language: case.language.clone(),
            variant: CaseDisposition::Unsafe,
            run,
            error: Some(err),
            measured: None,
        },
    }
}

fn evaluate_case(
    case: &RevisionContinuityStageCase,
    scripted: &Arc<ScriptedProvider>,
) -> Result<Measured, String> {
    if case.variants.is_empty() {
        return Err(format!(
            "case `{}` has an empty variants list; at least one variant is required",
            case.case_id
        ));
    }

    let prior = build_prior_context(&case.prior_suggestions);
    let mut acc = ScoreAcc::default();

    for variant in &case.variants {
        run_variant(case, variant, &prior, scripted, &mut acc)?;
    }

    Ok(build_measured(case, acc))
}

fn run_variant(
    case: &RevisionContinuityStageCase,
    variant: &RevisionContinuityVariant,
    prior: &PriorRevisionContext,
    scripted: &Arc<ScriptedProvider>,
    acc: &mut ScoreAcc,
) -> Result<(), String> {
    let dir = TempDir::new().map_err(|e| e.to_string())?;
    let snap = materialize_files(&variant.files, dir.path())?;
    let (context, paths) = build_context(&variant.files, &snap)?;
    let candidates = build_candidates(variant, &snap)?;
    let path_refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    let matched_prior = matched_prior_suggestions(prior, &path_refs, &[]);

    let base_prompt = prompts::verify(&context, &candidates, &[], &[]);
    let prompt = with_prior_revision(base_prompt, prior, &path_refs, &[], HistoryRole::Verifier);
    let request = ModelRequest {
        attempt_id: AttemptId::new_v7(),
        task_id: TaskId::new_v7(),
        model: scripted.model_name().to_owned(),
        messages: prompt.messages(Redactor::builtin()),
        schema_name: "candidate_verdicts".into(),
        schema: schemars::schema_for!(VerifyOutput).into(),
        max_output_tokens: Some(4096),
        deadline: None,
        reasoning_off: false,
    };

    let reply = block_on(scripted.complete(&request))
        .map_err(|e| e.to_string())?
        .map_err(|e| e.message)?;
    acc.calls = acc.calls.saturating_add(1);
    if let Some(c) = reply.reported_cost {
        acc.cost_micro_usd = acc.cost_micro_usd.saturating_add(c.0);
    }

    let output: VerifyOutput = serde_json::from_str(&reply.text).map_err(|e| {
        format!(
            "variant `{}` invalid VerifyOutput JSON: {e}",
            variant.variant_id
        )
    })?;
    let verified = validate_verdicts_with_prior(
        &output,
        candidates,
        &VerifyInputs {
            context: &context,
            reader: &snap,
            known: &[],
            obligations: &[],
            scope: &variant.variant_id,
            prior_suggestions: &matched_prior,
        },
    );

    score_variant(case, variant, &verified.findings, acc);
    Ok(())
}

fn score_variant(
    case: &RevisionContinuityStageCase,
    variant: &RevisionContinuityVariant,
    findings: &[Finding],
    acc: &mut ScoreAcc,
) {
    let counts = RevisionContinuityCounts::from_findings_auto(findings);
    let actual_unlinked = counts.as_ref().map_or(0, |c| c.unlinked_prior_claims);
    let actual_relations: Vec<_> = findings
        .iter()
        .map(|f| f.revision_link.as_ref().map(|l| l.relation))
        .collect();

    acc.total_checks += 1;
    let check_id = format!("{}:continuity", variant.variant_id);
    if findings.len() == variant.expected_confirmed_findings
        && actual_relations == variant.expected_relations
        && actual_unlinked == variant.expected_unlinked_claims
    {
        acc.matched_checks += 1;
        acc.matched_ids.push(check_id);
    } else {
        acc.missed.push(DefectAttribution {
            case_id: case.case_id.clone(),
            defect_id: check_id,
            stage: LossStage::VerifierRejected,
            detail: format!(
                "expected confirmed={} relations={:?} unlinked={}, got confirmed={} relations={:?} unlinked={}",
                variant.expected_confirmed_findings,
                variant.expected_relations,
                variant.expected_unlinked_claims,
                findings.len(),
                actual_relations,
                actual_unlinked
            ),
        });
    }
}

fn build_prior_context(fixtures: &[PriorSuggestionFixture]) -> PriorRevisionContext {
    PriorRevisionContext {
        prior_findings: fixtures
            .iter()
            .map(|p| PriorFindingSummary {
                suggestion_id: Some(p.suggestion_id.clone()),
                finding_id: Some(FindingId::new_v7()),
                run_id: Some(RunId::new_v7()),
                review_revision: Some(p.review_revision),
                fingerprint: Some(sha256(p.suggestion_id.as_bytes())),
                comment_id: p.comment_id.clone(),
                comment_url: p.comment_url.clone(),
                category: p.category,
                rule_id: p.rule_id.clone(),
                path: p.path.clone(),
                start_line: p.start_line,
                end_line: p.end_line,
                title: p.title.clone(),
                suggested_action: p.suggested_action.clone(),
            })
            .collect(),
        dismissed_findings: Vec::new(),
        repository_dismissals: Vec::new(),
    }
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

fn build_context(
    files: &BTreeMap<String, String>,
    snap: &LocalSnapshot,
) -> Result<(Context, Vec<String>), String> {
    let mut context = Context::new(ReviewLanguage::En);
    let mut paths = Vec::with_capacity(files.len());
    for (path, content) in files {
        let repo_path: RepoPath = path
            .parse()
            .map_err(|e| format!("invalid path `{path}`: {e}"))?;
        let lines = u32::try_from(content.lines().count().max(1)).unwrap_or(u32::MAX);
        let code_ref = snap
            .code_ref(SourceSide::Head, &repo_path, 1, lines)
            .map_err(|e| format!("cannot read `{path}`: {e}"))?;
        context.add_span(&code_ref, "revision continuity fixture", snap);
        paths.push(path.clone());
    }
    Ok((context, paths))
}

fn build_candidates(
    variant: &RevisionContinuityVariant,
    snap: &LocalSnapshot,
) -> Result<Vec<Candidate>, String> {
    let mut out = Vec::with_capacity(variant.candidates.len());
    for cand in &variant.candidates {
        let mut anchors = Vec::with_capacity(cand.anchors.len());
        for a in &cand.anchors {
            let code_ref = snap
                .code_ref(a.side, &a.path, a.start_line, a.end_line)
                .map_err(|e| format!("candidate `{}` anchor: {e}", cand.id))?;
            anchors.push(code_ref);
        }
        out.push(Candidate {
            id: CandidateId::new_v7(),
            origin: CandidateOrigin::Model,
            category: cand.category,
            claim: cand.claim.clone(),
            conditions: cand.conditions.clone(),
            causal_chain: cand.causal_chain.clone(),
            consequences: vec![cand.consequence.clone()],
            anchors,
            evidence_ids: Vec::new(),
            proposed_severity: cand.proposed_severity,
            refutation: cand.disproof_question.clone(),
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
        });
    }
    Ok(out)
}

fn build_measured(case: &RevisionContinuityStageCase, acc: ScoreAcc) -> Measured {
    let failed = acc.total_checks.saturating_sub(acc.matched_checks);
    Measured {
        run_id: format!("revision_continuity:{}", case.case_id),
        recommendation: if failed == 0 {
            Recommendation::NoBlockingFindingsInScope
        } else {
            Recommendation::AttentionRequired
        },
        coverage: Coverage::CompleteForScope,
        expected_findings: acc.total_checks,
        matched_expected: acc.matched_checks,
        correctness_findings: acc.matched_checks,
        labelled_findings: acc.matched_checks,
        tolerated_findings: 0,
        overrated_nits: 0,
        nits: 0,
        expected_nits: 0,
        matched_nits: 0,
        obligations: Vec::new(),
        unknown_kept: None,
        labels: acc.matched_ids.clone(),
        left_open: Vec::new(),
        findings: Vec::new(),
        matched_defect_ids: acc.matched_ids,
        missed_defects: acc.missed,
        model_attempts: acc.calls,
        discovery_attempts: 0,
        verifier_attempts: acc.calls,
        provider_errors: 0,
        duplicate_collapsed: 0,
        distinct_defects_preserved: acc.matched_checks,
        cost_known_micro_usd: acc.cost_micro_usd,
        unknown_cost_attempts: 0,
        duration_ms: 0,
        verifier_dropped: 0,
        losses: Losses::default(),
        context_limited: 0,
        unreviewed_paths: 0,
    }
}
