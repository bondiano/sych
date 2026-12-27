//! Head-blind executable expectation oracle runner and execution hook inside [`Session`] (`#370`).
//!
//! Enforces temporal AND structural head-blindness:
//! 1. [`Session::prepare_expectation_oracle`] runs BEFORE packets/analysis/HEAD observations,
//!    accepting only the parsed [`RequirementsDocument`], approved [`TypedChecksProfile`], and
//!    strictly `DIFF_BASE` baseline observations, and freezes the resulting [`FrozenExpectationSet`]
//!    as an `ArtifactKind::ExpectationSet` artifact (or reuses an existing cached set on hit).
//! 2. [`Session::execute_and_attach_oracle`] runs the frozen derived scenarios through `#369` +
//!    `#368` and attaches strictly advisory field-scoped [`RequirementRuntimeOutcome`]s to
//!    `ReviewResult.requirements_check`.

use std::collections::BTreeMap;

use sych_adapters::execution::{DockerRunner, RepeatedScenarioInput, run_derived_scenario_rounds};
use sych_core::config::{BillingKind, CheckRequest, Role};
use sych_core::expectation_oracle::{
    ExpectationCacheKey, ExpectationDerivationInput, FrozenExpectationSet, ORACLE_SCHEMA,
    OracleDraft, evaluate_derived_scenario, oracle_prompt, validate_oracle_draft,
};
use sych_core::model::{AttemptRecord, ChargeState, Limits as ModelLimits, TaskFailure};
use sych_core::requirements::{
    RequirementRuntimeOutcome, RequirementRuntimeVerdict, RequirementsDocument,
};
use sych_core::runtime_decision::{ComparisonPolicy, RuntimeExpectation};
use sych_core::runtime_obs::RuntimeObservationReport;
use sych_core::{MicroUsd, ReviewResult, SourceSide, Timestamp, UsageSummary};
use sych_storage::{ArtifactKind, RunHandle, RunLedger, Storage};

use super::session::Session;

/// Prepared oracle output created BEFORE any `HEAD` code or observation is inspected.
pub(super) enum OraclePlan {
    /// Execution controls or budget prevented running scenarios; attach explicit gaps only.
    Gaps {
        outcomes: BTreeMap<String, RequirementRuntimeOutcome>,
        attempts: Vec<AttemptRecord>,
    },
    /// Frozen expectation set ready for isolated multi-round execution against `DIFF_BASE`/`HEAD`.
    Ready {
        profile_name: String,
        frozen: FrozenExpectationSet,
        attempts: Vec<AttemptRecord>,
    },
}

impl Session<'_> {
    /// Phase 1 (BEFORE `HEAD` analysis): checks opt-in controls, loads or derives & freezes the
    /// head-blind [`FrozenExpectationSet`], and pins it into `storage` before `HEAD` runs.
    pub(super) async fn prepare_expectation_oracle(
        &self,
        storage: &Storage,
        run: &RunHandle,
    ) -> Option<OraclePlan> {
        let doc = self.requirements.as_ref()?;
        let profile_name = match self.select_oracle_profile(doc)? {
            Ok(name) => name,
            Err(gap) => return Some(gap),
        };
        let typed_profile = self.execution.profiles[&profile_name]
            .typed_checks
            .as_ref()?;

        // Strictly DIFF_BASE observations only; HEAD observations are structurally excluded.
        let base_obs: Vec<RuntimeObservationReport> = self
            .facts
            .ci
            .iter()
            .filter(|f| f.side == Some(SourceSide::DiffBase))
            .filter_map(|f| f.runtime_observations.as_deref().cloned())
            .filter(|obs| obs.identity.side == SourceSide::DiffBase)
            .collect();

        let input = match ExpectationDerivationInput::new(
            doc,
            &profile_name,
            typed_profile,
            &base_obs,
            self.language,
        ) {
            Ok(i) => i,
            Err(why) => {
                return Some(gap_plan(
                    doc,
                    RequirementRuntimeVerdict::Inconclusive,
                    "INVALID_ORACLE_INPUT",
                    &why,
                    Vec::new(),
                ));
            }
        };
        let cache_key = match input.cache_key() {
            Ok(k) => k,
            Err(err) => {
                return Some(gap_plan(
                    doc,
                    RequirementRuntimeVerdict::Inconclusive,
                    "ORACLE_CACHE_KEY_ERROR",
                    &err.to_string(),
                    Vec::new(),
                ));
            }
        };
        let role = cache_key.storage_role();

        if let Ok(Some(cached)) = storage
            .load_latest_role_artifact::<FrozenExpectationSet>(&run.partition, &role)
            .await
        {
            let _ = storage
                .put_artifact(run, &role, ArtifactKind::ExpectationSet, &cached, self.now)
                .await;
            return Some(OraclePlan::Ready {
                profile_name,
                frozen: cached,
                attempts: Vec::new(),
            });
        }

        Some(
            self.derive_fresh_oracle(storage, run, doc, &profile_name, &input, &cache_key)
                .await,
        )
    }

    fn select_oracle_profile(
        &self,
        doc: &RequirementsDocument,
    ) -> Option<Result<String, OraclePlan>> {
        let candidates: Vec<&String> = self
            .execution
            .profiles
            .iter()
            .filter(|(_, p)| {
                p.typed_checks
                    .as_ref()
                    .is_some_and(|t| t.derive_expectations)
            })
            .map(|(name, _)| name)
            .collect();
        if candidates.is_empty() {
            return None;
        }

        if self.fork.is_fork() {
            return Some(Err(gap_plan(
                doc,
                RequirementRuntimeVerdict::Skipped,
                "FORK_REFUSED",
                "fork pull requests cannot run derived runtime expectations",
                Vec::new(),
            )));
        }

        if !self.execution.enabled {
            return Some(Err(gap_plan(
                doc,
                RequirementRuntimeVerdict::Skipped,
                "EXECUTION_DISABLED",
                "server execution.enabled is false; derived runtime expectations did not run",
                Vec::new(),
            )));
        }

        match candidates
            .into_iter()
            .find(|name| self.execution.allowed_profiles.contains(name))
            .cloned()
        {
            Some(name) => Some(Ok(name)),
            None => Some(Err(gap_plan(
                doc,
                RequirementRuntimeVerdict::Skipped,
                "PROFILE_REVOKED",
                "no profile with typed_checks.derive_expectations is in execution.allowed_profiles",
                Vec::new(),
            ))),
        }
    }

    async fn derive_fresh_oracle(
        &self,
        storage: &Storage,
        run: &RunHandle,
        doc: &RequirementsDocument,
        profile_name: &str,
        input: &ExpectationDerivationInput<'_>,
        cache_key: &ExpectationCacheKey,
    ) -> OraclePlan {
        let Some(model) = self.model else {
            return gap_plan(
                doc,
                RequirementRuntimeVerdict::Inconclusive,
                "MODEL_UNAVAILABLE",
                "expectation derivation requires a configured model profile (skipped under `--models fake`)",
                Vec::new(),
            );
        };

        let purpose = self.purpose();
        let limits = ModelLimits::new(self.budgets, purpose);
        let ledger = RunLedger::new(storage, run, Timestamp::now);
        let router = model.router(&ledger, run.id, purpose, limits, None, BTreeMap::new());
        let prompt = oracle_prompt(input);
        let outcome = router
            .leaving::<OracleDraft>(Role::Verifier, &prompt, ORACLE_SCHEMA, 0)
            .await;
        let attempts = outcome.attempts;
        let draft = match outcome.value {
            Ok(d) => d,
            Err(TaskFailure::Budget { denied }) => {
                return gap_plan(
                    doc,
                    RequirementRuntimeVerdict::Inconclusive,
                    "BUDGET_EXHAUSTED",
                    &format!("expectation oracle stopped by run budget: {denied:?}"),
                    attempts,
                );
            }
            Err(other) if other.quota_exhausted() => {
                return gap_plan(
                    doc,
                    RequirementRuntimeVerdict::Inconclusive,
                    "BUDGET_EXHAUSTED",
                    "expectation oracle stopped by model provider quota",
                    attempts,
                );
            }
            Err(other) => {
                return gap_plan(
                    doc,
                    RequirementRuntimeVerdict::Inconclusive,
                    "ORACLE_MODEL_FAILED",
                    &format!("expectation oracle model call failed: {other:?}"),
                    attempts,
                );
            }
        };

        let frozen = validate_oracle_draft(input, cache_key, draft, self.redactor);
        let role = cache_key.storage_role();
        if let Err(err) = storage
            .put_artifact(run, &role, ArtifactKind::ExpectationSet, &frozen, self.now)
            .await
        {
            tracing::warn!(run = %run.id, error = %err, "failed to pin frozen expectation set");
        }

        OraclePlan::Ready {
            profile_name: profile_name.to_owned(),
            frozen,
            attempts,
        }
    }

    /// Phase 2 (AFTER freeze): runs derived scenarios through `#369` + `#368` and attaches
    /// strictly advisory outcomes onto `result.requirements_check`.
    pub(super) fn execute_and_attach_oracle(&self, plan: OraclePlan, result: &mut ReviewResult) {
        let (outcomes, attempts) = match plan {
            OraclePlan::Gaps { outcomes, attempts } => (outcomes, attempts),
            OraclePlan::Ready {
                profile_name,
                frozen,
                attempts,
            } => (
                self.execute_frozen_scenarios(&profile_name, &frozen),
                attempts,
            ),
        };

        merge_oracle_attempts(&attempts, &mut result.usage_summary);

        let Some(report) = result.requirements_check.as_mut() else {
            return;
        };
        for row in &mut report.rows {
            if let Some(outcome) = outcomes.get(&row.criterion_id) {
                row.runtime_check = Some(outcome.clean(self.redactor));
            }
        }
    }

    fn execute_frozen_scenarios(
        &self,
        profile_name: &str,
        frozen: &FrozenExpectationSet,
    ) -> BTreeMap<String, RequirementRuntimeOutcome> {
        let mut outcomes: BTreeMap<String, RequirementRuntimeOutcome> = BTreeMap::new();
        for rej in &frozen.rejected_criteria {
            outcomes.insert(
                rej.criterion_id.clone(),
                RequirementRuntimeOutcome {
                    verdict: RequirementRuntimeVerdict::Inconclusive,
                    detail: rej.detail.clone(),
                    cache_digest: Some(frozen.cache_digest.clone()),
                    supporting_excerpt: None,
                    field_outcomes: Vec::new(),
                    evidence_ids: Vec::new(),
                    gap_code: Some(rej.reason_code.clone()),
                },
            );
        }

        let runner = self.isolated_runner.as_deref().unwrap_or(&DockerRunner);
        let default_policy = ComparisonPolicy::default();
        let policy = self
            .execution
            .profiles
            .get(profile_name)
            .and_then(|p| p.stability.as_ref())
            .unwrap_or(&default_policy);

        for scenario in &frozen.derived_scenarios {
            let check = CheckRequest {
                profile: profile_name.to_owned(),
                params: BTreeMap::new(),
            };
            let plain_expectations: Vec<RuntimeExpectation> = scenario
                .expectations
                .iter()
                .map(|t| t.expectation.clone())
                .collect();
            let input = RepeatedScenarioInput {
                snapshot: self.snap,
                execution: self.execution,
                check: &check,
                spec: None,
                typed_checks: Some(&scenario.typed_plan),
                policy,
                expectations: &plain_expectations,
                redactor: self.redactor,
                runner,
                cancel: Some(&self.cancel_flag),
            };
            let outcome = match run_derived_scenario_rounds(&input, scenario.baseline_mode) {
                Ok(ran) => evaluate_derived_scenario(
                    scenario,
                    &ran.sequence.rounds,
                    policy,
                    ran.sequence.run_state,
                    &frozen.cache_digest,
                ),
                Err(gap) => RequirementRuntimeOutcome {
                    verdict: RequirementRuntimeVerdict::Inconclusive,
                    detail: gap.detail,
                    cache_digest: Some(frozen.cache_digest.clone()),
                    supporting_excerpt: Some(scenario.supporting_excerpt.clone()),
                    field_outcomes: Vec::new(),
                    evidence_ids: Vec::new(),
                    gap_code: Some(gap.code),
                },
            };
            outcomes.insert(scenario.criterion_id.clone(), outcome);
        }

        outcomes
    }
}

fn gap_plan(
    doc: &RequirementsDocument,
    verdict: RequirementRuntimeVerdict,
    code: &str,
    detail: &str,
    attempts: Vec<AttemptRecord>,
) -> OraclePlan {
    let mut outcomes = BTreeMap::new();
    for c in &doc.criteria {
        outcomes.insert(
            c.id.clone(),
            RequirementRuntimeOutcome {
                verdict,
                detail: detail.to_owned(),
                cache_digest: None,
                supporting_excerpt: None,
                field_outcomes: Vec::new(),
                evidence_ids: Vec::new(),
                gap_code: Some(code.to_owned()),
            },
        );
    }
    OraclePlan::Gaps { outcomes, attempts }
}

fn merge_oracle_attempts(attempts: &[AttemptRecord], usage: &mut UsageSummary) {
    for a in attempts {
        usage.model_attempts = usage.model_attempts.saturating_add(1);
        if a.charge_state != ChargeState::Released && !a.usage.complete() {
            usage.unknown_usage_attempts = usage.unknown_usage_attempts.saturating_add(1);
        }

        usage.input_tokens = usage
            .input_tokens
            .saturating_add(a.usage.input_tokens.unwrap_or(0));
        usage.output_tokens = usage
            .output_tokens
            .saturating_add(a.usage.output_tokens.unwrap_or(0));
        usage.reasoning_tokens = usage
            .reasoning_tokens
            .saturating_add(a.usage.reasoning_tokens.unwrap_or(0));
        if let Some(r) = a.reference {
            usage.cost.reference_estimate =
                MicroUsd(usage.cost.reference_estimate.0.saturating_add(r.0));
        }

        match (a.charge_state, a.charge) {
            (ChargeState::Settled, Some(charge)) => {
                usage.cost.known = MicroUsd(usage.cost.known.0.saturating_add(charge.0));
            }
            (ChargeState::Released, _) => {}
            (ChargeState::Settled, None) if a.billing == BillingKind::SubscriptionQuota => {}
            _ => {
                usage.cost.unknown_cost_attempts =
                    usage.cost.unknown_cost_attempts.saturating_add(1);
            }
        }
    }
}
