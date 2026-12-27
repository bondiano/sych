//! Deterministic validator turning a head-blind [`OracleDraft`] into an immutable
//! [`FrozenExpectationSet`] before any `HEAD` code or observation is inspected.

use std::collections::{BTreeMap, BTreeSet};

use crate::requirements::RequirementCriterion;
use crate::runtime_decision::RuntimeExpectation;
use crate::typed_checks::{TypedCheckPlan, TypedCheckSpec};
use crate::{Redactor, SchemaVersion, neutralize_prose};

use super::prompt::{DerivedScenarioDraft, OracleDraft};
use super::{
    DerivedRequirementScenario, ExpectationCacheKey, ExpectationDerivationInput,
    FrozenExpectationSet, MAX_DERIVED_SCENARIOS, ORACLE_BUILDER_VERSION, RejectedCriterion,
    TaggedExpectation,
};

pub const REASON_FABRICATED_QUOTE: &str = "FABRICATED_QUOTE";
pub const REASON_VAGUE_OR_UNTESTABLE: &str = "VAGUE_OR_UNTESTABLE";
pub const REASON_UNSUPPORTED_OPERATION: &str = "UNSUPPORTED_OPERATION";
pub const REASON_INVENTED_OBSERVATION: &str = "INVENTED_OBSERVATION";

/// Deterministically validates every scenario in `draft` against `input`, rejecting fabricated
/// quotes, vague/empty assertions, unapproved HTTP/SQL/functional operations, and expectations
/// targeting unknown check IDs.
#[must_use]
pub fn validate_oracle_draft(
    input: &ExpectationDerivationInput<'_>,
    cache_key: &ExpectationCacheKey,
    draft: OracleDraft,
    redactor: &Redactor,
) -> FrozenExpectationSet {
    let clean = |s: &str| neutralize_prose(&redactor.redact(s));
    let criteria_by_id: BTreeMap<&str, &RequirementCriterion> = input
        .requirements()
        .criteria
        .iter()
        .map(|c| (c.id.as_str(), c))
        .collect();

    let mut derived_scenarios = Vec::new();
    let mut rejected_criteria = Vec::new();

    for rej in draft.rejected {
        let source_lines = criteria_by_id
            .get(rej.criterion_id.as_str())
            .map(|c| c.source_lines);
        rejected_criteria.push(RejectedCriterion {
            criterion_id: clean(&rej.criterion_id),
            source_lines,
            reason_code: clean(&rej.reason_code),
            detail: clean(&rej.detail),
        });
    }

    for (idx, scenario) in draft.scenarios.into_iter().enumerate() {
        if idx >= MAX_DERIVED_SCENARIOS {
            rejected_criteria.push(RejectedCriterion {
                criterion_id: clean(&scenario.criterion_id),
                source_lines: criteria_by_id
                    .get(scenario.criterion_id.as_str())
                    .map(|c| c.source_lines),
                reason_code: "SCENARIO_LIMIT_EXCEEDED".into(),
                detail: format!("exceeded maximum of {MAX_DERIVED_SCENARIOS} derived scenarios"),
            });
            continue;
        }

        match validate_one_scenario(input, &criteria_by_id, scenario, &clean) {
            Ok(valid) => derived_scenarios.push(valid),
            Err(rej) => rejected_criteria.push(rej),
        }
    }

    FrozenExpectationSet {
        schema_version: SchemaVersion,
        builder_version: ORACLE_BUILDER_VERSION,
        cache_digest: cache_key.cache_digest.clone(),
        requirements_sha256: cache_key.requirements_sha256.clone(),
        profile_name: clean(input.profile_name()),
        derived_scenarios,
        rejected_criteria,
    }
}

fn validate_one_scenario(
    input: &ExpectationDerivationInput<'_>,
    criteria_by_id: &BTreeMap<&str, &RequirementCriterion>,
    scenario: DerivedScenarioDraft,
    clean: &dyn Fn(&str) -> String,
) -> Result<DerivedRequirementScenario, RejectedCriterion> {
    let Some(criterion) = criteria_by_id.get(scenario.criterion_id.as_str()).copied() else {
        return Err(RejectedCriterion {
            criterion_id: clean(&scenario.criterion_id),
            source_lines: None,
            reason_code: REASON_FABRICATED_QUOTE.into(),
            detail: format!(
                "criterion `{}` does not exist in {}",
                clean(&scenario.criterion_id),
                input.requirements().source_label
            ),
        });
    };

    let excerpt = scenario.supporting_excerpt.trim();
    if excerpt.is_empty() || !criterion.text.contains(excerpt) {
        return Err(RejectedCriterion {
            criterion_id: criterion.id.clone(),
            source_lines: Some(criterion.source_lines),
            reason_code: REASON_FABRICATED_QUOTE.into(),
            detail: "supporting_excerpt is not an exact substring of the cited requirement".into(),
        });
    }

    if scenario.checks.is_empty() || scenario.expectations.is_empty() {
        return Err(RejectedCriterion {
            criterion_id: criterion.id.clone(),
            source_lines: Some(criterion.source_lines),
            reason_code: REASON_VAGUE_OR_UNTESTABLE.into(),
            detail: "derived scenario must specify at least one typed check and one explicit expectation"
                .into(),
        });
    }

    let typed_plan = TypedCheckPlan {
        schema_version: SchemaVersion,
        checks: scenario.checks,
    };
    if let Err(errors) = input.operation_contract().validate_plan(&typed_plan) {
        return Err(RejectedCriterion {
            criterion_id: criterion.id.clone(),
            source_lines: Some(criterion.source_lines),
            reason_code: REASON_UNSUPPORTED_OPERATION.into(),
            detail: clean(&errors.join("; ")),
        });
    }

    let check_ids: BTreeSet<&str> = typed_plan.checks.iter().map(TypedCheckSpec::id).collect();
    let mut seen_exp_ids = BTreeSet::new();
    let mut expectations = Vec::with_capacity(scenario.expectations.len());
    for exp in scenario.expectations {
        let obs_id = expectation_observation_id(&exp.expectation);
        if !check_ids.contains(obs_id) {
            return Err(RejectedCriterion {
                criterion_id: criterion.id.clone(),
                source_lines: Some(criterion.source_lines),
                reason_code: REASON_INVENTED_OBSERVATION.into(),
                detail: format!(
                    "expectation `{}` references unknown observation_id `{obs_id}` not in typed_plan",
                    clean(&exp.expectation_id)
                ),
            });
        }

        if exp.expectation_id.trim().is_empty() || !seen_exp_ids.insert(exp.expectation_id.clone())
        {
            return Err(RejectedCriterion {
                criterion_id: criterion.id.clone(),
                source_lines: Some(criterion.source_lines),
                reason_code: REASON_VAGUE_OR_UNTESTABLE.into(),
                detail: format!(
                    "duplicate or empty expectation_id `{}`",
                    clean(&exp.expectation_id)
                ),
            });
        }

        expectations.push(TaggedExpectation {
            expectation_id: clean(&exp.expectation_id),
            role: exp.role,
            field_label: clean(&exp.field_label),
            expectation: exp.expectation,
        });
    }

    Ok(DerivedRequirementScenario {
        criterion_id: criterion.id.clone(),
        source_lines: criterion.source_lines,
        supporting_excerpt: clean(excerpt),
        baseline_mode: scenario.baseline_mode,
        typed_plan,
        expectations,
    })
}

fn expectation_observation_id(exp: &RuntimeExpectation) -> &str {
    match exp {
        RuntimeExpectation::ScalarEquals { observation_id, .. }
        | RuntimeExpectation::EventsEqual { observation_id, .. }
        | RuntimeExpectation::EventCountEquals { observation_id, .. }
        | RuntimeExpectation::ExitCodeEquals { observation_id, .. } => observation_id.as_str(),
    }
}
