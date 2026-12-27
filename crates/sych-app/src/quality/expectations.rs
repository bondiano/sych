//! Isolated `#370` head-blind expectation oracle stage evaluation
//! (`sych eval measure --stage expectations`):
//!
//! 1. Wraps `ScriptedProvider` with [`LeakCheckingProvider`] that inspects every outgoing
//!    `ModelRequest.messages` for `schema_name == "expectation_oracle"` and hard-fails if any
//!    planted diff, `HEAD` source, or `HEAD` observation canary appears.
//! 2. Verifies deterministic freezing into `Storage` (`ArtifactKind::ExpectationSet`) and cache
//!    reuse across paired differing `HEAD` implementations with 0 repeat oracle calls.
//! 3. Verifies derived/rejected counts and per-criterion field-scoped verdicts across conforming
//!    and faulty `HEAD` variants.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use sych_core::eval_quality::{
    DefectAttribution, ExpectationHeadVariant, ExpectationStageCase, LossStage,
};
use sych_core::expectation_oracle::{
    ExpectationDerivationInput, FrozenExpectationSet, ORACLE_SCHEMA, OracleDraft,
    evaluate_derived_scenario, oracle_prompt, validate_oracle_draft,
};
use sych_core::model::{ErrorKind, ModelProvider, ModelReply, ModelRequest, ProviderError};
use sych_core::requirements::parse_requirements_markdown;
use sych_core::runtime_decision::{ComparisonPolicy, RoundOutcome, RoundRecord, RunBudgetState};
use sych_core::runtime_obs::RuntimeObservationReport;
use sych_core::{
    AttemptId, Coverage, PolicySnapshotId, Recommendation, Redactor, ReviewLanguage, SourceSide,
    SourceSnapshotId, TaskId, Timestamp, sha256,
};
use sych_storage::{ArtifactKind, Database, Partition, Storage, StoreConfig, TENANT_LOCAL};
use tempfile::TempDir;

use super::CaseDisposition;
use super::score::{Measured, RunReport};
use super::scripted_provider::ScriptedProvider;
use super::stages::Losses;
use crate::storage::block_on;

/// `ModelProvider` wrapper that inspects every outgoing `expectation_oracle` prompt and fails
/// loudly if any planted diff, `HEAD` source, or `HEAD` observation canary leaks into it.
pub struct LeakCheckingProvider {
    inner: Arc<ScriptedProvider>,
    canaries: Vec<String>,
    oracle_calls: Arc<AtomicUsize>,
}

impl LeakCheckingProvider {
    #[must_use]
    pub fn new(inner: Arc<ScriptedProvider>, canaries: Vec<String>) -> Self {
        Self {
            inner,
            canaries,
            oracle_calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    #[must_use]
    pub fn oracle_calls(&self) -> usize {
        self.oracle_calls.load(Ordering::SeqCst)
    }
}

impl ModelProvider for LeakCheckingProvider {
    async fn complete(&self, request: &ModelRequest) -> Result<ModelReply, ProviderError> {
        if request.schema_name == ORACLE_SCHEMA {
            self.oracle_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(canary) = find_leaked_canary(request, &self.canaries) {
                return Err(ProviderError {
                    kind: ErrorKind::Unsupported,
                    message: format!(
                        "LEAK_DETECTED: head/diff canary `{canary}` appeared inside `{ORACLE_SCHEMA}` prompt"
                    ),
                    dispatched: false,
                    retry_after_seconds: None,
                });
            }
        }

        self.inner.complete(request).await
    }
}

fn find_leaked_canary(request: &ModelRequest, canaries: &[String]) -> Option<String> {
    for msg in &request.messages {
        for canary in canaries {
            if !canary.is_empty() && msg.content.contains(canary.as_str()) {
                return Some(canary.clone());
            }
        }
    }
    None
}

/// Runs one paired [`ExpectationStageCase`] through head-blind derivation, leak-canary
/// inspection, frozen cache reuse across differing `HEAD` variants, and deterministic evaluation.
pub(super) fn run_case(
    case: &ExpectationStageCase,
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

#[derive(Default)]
struct ScoreAcc {
    total_checks: u32,
    matched_checks: u32,
    matched_ids: Vec<String>,
    missed: Vec<DefectAttribution>,
}

fn evaluate_case(
    case: &ExpectationStageCase,
    scripted: &Arc<ScriptedProvider>,
) -> Result<Measured, String> {
    let doc =
        parse_requirements_markdown("task.md", &case.requirements_markdown, Redactor::builtin())?;
    let input = ExpectationDerivationInput::new(
        &doc,
        &case.profile_name,
        &case.operation_contract,
        &case.base_observations,
        ReviewLanguage::En,
    )?;
    let key = input.cache_key().map_err(|e| e.to_string())?;
    let role = key.storage_role();

    let canaries: Vec<String> = case
        .head_variants
        .iter()
        .flat_map(|v| {
            [
                v.diff_canary.clone(),
                v.head_source_canary.clone(),
                v.head_obs_canary.clone(),
            ]
        })
        .collect();
    let provider = LeakCheckingProvider::new(Arc::clone(scripted), canaries);
    let request = oracle_model_request(&input);

    let mut frozen_cache: BTreeMap<String, FrozenExpectationSet> = BTreeMap::new();
    let mut acc = ScoreAcc::default();
    let mut cost_micro_usd = 0u64;
    let mut frozen_set: Option<FrozenExpectationSet> = None;

    for (v_idx, variant) in case.head_variants.iter().enumerate() {
        let active_frozen = if let Some(cached) = frozen_cache.get(&role) {
            cached.clone()
        } else {
            let reply = block_on(provider.complete(&request))
                .map_err(|e| e.to_string())?
                .map_err(|e| e.message)?;
            if let Some(c) = reply.reported_cost {
                cost_micro_usd = cost_micro_usd.saturating_add(c.0);
            }

            let draft: OracleDraft = serde_json::from_str(&reply.text)
                .map_err(|e| format!("invalid OracleDraft JSON: {e}"))?;
            let frozen = validate_oracle_draft(&input, &key, draft, Redactor::builtin());
            frozen_cache.insert(role.clone(), frozen.clone());
            frozen
        };
        if v_idx == 0 {
            frozen_set = Some(active_frozen.clone());
        } else if provider.oracle_calls() != 1 {
            return Err(format!(
                "variant `{}` did not reuse frozen expectation cache (oracle calls: {})",
                variant.variant_id,
                provider.oracle_calls()
            ));
        }

        score_variant(case, variant, &active_frozen, &mut acc);
    }

    let frozen = frozen_set.ok_or_else(|| "case had no head_variants".to_owned())?;
    score_derived_counts(case, &frozen, &mut acc);

    let dir = TempDir::new().map_err(|e| e.to_string())?;
    let store_cfg = StoreConfig {
        database: Database::Sqlite(dir.path().join("eval.db")),
        artifacts: dir.path().join("artifacts"),
    };
    verify_storage_roundtrip(&store_cfg, &role, &frozen)?;

    Ok(build_measured(
        case,
        acc,
        provider.oracle_calls(),
        cost_micro_usd,
    ))
}

fn oracle_model_request(input: &ExpectationDerivationInput<'_>) -> ModelRequest {
    let prompt = oracle_prompt(input);
    ModelRequest {
        attempt_id: AttemptId::new_v7(),
        task_id: TaskId::new_v7(),
        model: "scripted-expectations".into(),
        messages: prompt.messages(Redactor::builtin()),
        schema_name: ORACLE_SCHEMA.into(),
        schema: schemars::schema_for!(OracleDraft).into(),
        max_output_tokens: Some(4096),
        deadline: None,
        reasoning_off: false,
    }
}

fn score_variant(
    case: &ExpectationStageCase,
    variant: &ExpectationHeadVariant,
    active_frozen: &FrozenExpectationSet,
    acc: &mut ScoreAcc,
) {
    let policy = ComparisonPolicy::default();
    for (criterion_id, want) in &variant.expected_verdicts {
        acc.total_checks += 1;
        let check_id = format!("{}:{criterion_id}", variant.variant_id);
        let Some(scenario) = active_frozen
            .derived_scenarios
            .iter()
            .find(|s| s.criterion_id == *criterion_id)
        else {
            acc.missed.push(DefectAttribution {
                case_id: case.case_id.clone(),
                defect_id: check_id,
                stage: LossStage::NotDiscovered,
                detail: format!("criterion `{criterion_id}` had no derived scenario"),
            });
            continue;
        };

        let rounds = build_variant_rounds(&case.base_observations, &variant.head_observations);
        let outcome = evaluate_derived_scenario(
            scenario,
            &rounds,
            &policy,
            RunBudgetState::Active,
            &active_frozen.cache_digest,
        );
        if outcome.verdict == *want {
            acc.matched_checks += 1;
            acc.matched_ids.push(check_id);
        } else {
            acc.missed.push(DefectAttribution {
                case_id: case.case_id.clone(),
                defect_id: check_id,
                stage: LossStage::VerifierRejected,
                detail: format!(
                    "expected verdict {:?}, got {:?} ({})",
                    want, outcome.verdict, outcome.detail
                ),
            });
        }
    }
}

fn score_derived_counts(
    case: &ExpectationStageCase,
    frozen: &FrozenExpectationSet,
    acc: &mut ScoreAcc,
) {
    acc.total_checks += 1;
    let count_id = "derived_and_rejected_counts".to_owned();
    if frozen.derived_scenarios.len() == case.expected_derived_count
        && frozen.rejected_criteria.len() == case.expected_rejected_count
    {
        acc.matched_checks += 1;
        acc.matched_ids.push(count_id);
    } else {
        acc.missed.push(DefectAttribution {
            case_id: case.case_id.clone(),
            defect_id: count_id,
            stage: LossStage::VerifierRejected,
            detail: format!(
                "expected derived={} rejected={}, got derived={} rejected={}",
                case.expected_derived_count,
                case.expected_rejected_count,
                frozen.derived_scenarios.len(),
                frozen.rejected_criteria.len()
            ),
        });
    }
}

fn build_measured(
    case: &ExpectationStageCase,
    acc: ScoreAcc,
    oracle_calls: usize,
    cost_micro_usd: u64,
) -> Measured {
    let failed = acc.total_checks.saturating_sub(acc.matched_checks);
    let calls = u32::try_from(oracle_calls).unwrap_or(u32::MAX);
    Measured {
        run_id: format!("expectations:{}", case.case_id),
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
        model_attempts: calls,
        discovery_attempts: 0,
        verifier_attempts: calls,
        provider_errors: 0,
        duplicate_collapsed: 0,
        distinct_defects_preserved: acc.matched_checks,
        cost_known_micro_usd: cost_micro_usd,
        unknown_cost_attempts: 0,
        duration_ms: 0,
        verifier_dropped: 0,
        losses: Losses::default(),
        context_limited: 0,
        unreviewed_paths: 0,
    }
}

fn build_variant_rounds(
    base_obs: &[RuntimeObservationReport],
    head_obs: &[RuntimeObservationReport],
) -> Vec<RoundRecord> {
    let mut rounds = Vec::new();
    for (idx, obs) in base_obs.iter().enumerate() {
        rounds.push(RoundRecord {
            side: SourceSide::DiffBase,
            round: u32::try_from(idx + 1).unwrap_or(u32::MAX),
            elapsed_ms: 5,
            outcome: RoundOutcome::Observed {
                report: Box::new(obs.clone()),
                evidence_id: None,
            },
        });
    }
    for (idx, obs) in head_obs.iter().enumerate() {
        rounds.push(RoundRecord {
            side: SourceSide::Head,
            round: u32::try_from(idx + 1).unwrap_or(u32::MAX),
            elapsed_ms: 5,
            outcome: RoundOutcome::Observed {
                report: Box::new(obs.clone()),
                evidence_id: None,
            },
        });
    }
    rounds
}

fn verify_storage_roundtrip(
    store_cfg: &StoreConfig,
    role: &str,
    frozen: &FrozenExpectationSet,
) -> Result<(), String> {
    let res: Result<(), String> = block_on(async {
        Storage::migrate(store_cfg)
            .await
            .map_err(|e| e.to_string())?;
        let storage = Storage::open(store_cfg).await.map_err(|e| e.to_string())?;
        let partition = Partition {
            tenant_id: TENANT_LOCAL.into(),
            access_scope: "eval-expectations".into(),
        };
        let source_id = SourceSnapshotId(sha256(b"eval-source"));
        let policy_id = PolicySnapshotId(sha256(b"eval-policy"));
        let run = storage
            .begin_run(
                &partition,
                "eval-change",
                &source_id,
                &policy_id,
                Timestamp::now(),
            )
            .await
            .map_err(|e| e.to_string())?;
        storage
            .put_artifact(
                &run,
                role,
                ArtifactKind::ExpectationSet,
                frozen,
                Timestamp::now(),
            )
            .await
            .map_err(|e| e.to_string())?;
        let loaded: FrozenExpectationSet = storage
            .load_artifact(&partition.tenant_id, run.id, role)
            .await
            .map_err(|e| e.to_string())?;
        if &loaded != frozen {
            return Err("stored FrozenExpectationSet differed after round-trip".into());
        }

        Ok(())
    })
    .map_err(|e| e.to_string())?;
    res
}
