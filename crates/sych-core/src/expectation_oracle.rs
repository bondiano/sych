//! Head-blind executable expectation oracle (`#370`): derives typed runtime scenarios and
//! field-scoped expectations strictly from explicit task requirements (`#363`), approved
//! operation contracts (`#369`), and optional `DIFF_BASE`-only baseline observations.
//!
//! Type-enforced zero-leakage: [`ExpectationDerivationInput`] physically cannot hold a PR diff,
//! `HEAD` source, `HEAD` observations, or prior review findings, and its constructor rejects any
//! non-`DIFF_BASE` observation.

mod evaluate;
mod prompt;
#[cfg(test)]
mod tests;
mod validate;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::requirements::{LineRange, RequirementsDocument};
use crate::runtime_decision::RuntimeExpectation;
use crate::runtime_obs::RuntimeObservationReport;
use crate::typed_checks::{TypedCheckPlan, TypedChecksProfile};
use crate::{ReviewLanguage, SchemaVersion, Sha256Digest, SourceSide, canonical_sha256};

pub use crate::requirements::{
    ExpectationRole, FieldExpectationOutcome, RequirementRuntimeOutcome, RequirementRuntimeVerdict,
};

pub use evaluate::{evaluate_derived_scenario, evaluate_single_expectation};
pub use prompt::{
    DerivedScenarioDraft, ORACLE_SCHEMA, ORACLE_TEMPLATE, OracleDraft, RejectedCriterionDraft,
    TaggedExpectationDraft, oracle_prompt,
};
pub use validate::{
    REASON_FABRICATED_QUOTE, REASON_INVENTED_OBSERVATION, REASON_UNSUPPORTED_OPERATION,
    REASON_VAGUE_OR_UNTESTABLE, validate_oracle_draft,
};

/// Monotonic builder version mixed into [`ExpectationCacheKey`] so oracle prompt/schema upgrades
/// cleanly invalidate frozen expectation sets.
pub const ORACLE_BUILDER_VERSION: u32 = 1;

/// Maximum derived executable scenarios accepted from a single oracle call.
pub const MAX_DERIVED_SCENARIOS: usize = 20;

/// Type-enforced head-blind inputs for deriving executable expectations before observing `HEAD`.
///
/// This struct intentionally has NO fields for `DiffManifest`, `HEAD` source files, `HEAD`
/// observations, or prior review findings, and [`ExpectationDerivationInput::new`] rejects any
/// observation whose `identity.side != SourceSide::DiffBase`.
#[derive(Debug, Clone)]
pub struct ExpectationDerivationInput<'a> {
    requirements: &'a RequirementsDocument,
    profile_name: &'a str,
    operation_contract: &'a TypedChecksProfile,
    base_observations: &'a [RuntimeObservationReport],
    language: ReviewLanguage,
}

impl<'a> ExpectationDerivationInput<'a> {
    /// Constructs a validated head-blind input bundle.
    ///
    /// # Errors
    /// Returns an error if `profile_name` is empty or any observation in `base_observations`
    /// is not strictly bound to [`SourceSide::DiffBase`].
    pub fn new(
        requirements: &'a RequirementsDocument,
        profile_name: &'a str,
        operation_contract: &'a TypedChecksProfile,
        base_observations: &'a [RuntimeObservationReport],
        language: ReviewLanguage,
    ) -> Result<Self, String> {
        if profile_name.trim().is_empty() {
            return Err("profile_name must not be empty".into());
        }

        for obs in base_observations {
            if obs.identity.side != SourceSide::DiffBase {
                return Err(format!(
                    "expectation oracle input rejected non-DIFF_BASE observation `{}` (side: {:?})",
                    obs.identity.scenario_id, obs.identity.side
                ));
            }
        }

        Ok(Self {
            requirements,
            profile_name,
            operation_contract,
            base_observations,
            language,
        })
    }

    #[must_use]
    pub const fn requirements(&self) -> &'a RequirementsDocument {
        self.requirements
    }

    #[must_use]
    pub const fn profile_name(&self) -> &'a str {
        self.profile_name
    }

    #[must_use]
    pub const fn operation_contract(&self) -> &'a TypedChecksProfile {
        self.operation_contract
    }

    #[must_use]
    pub const fn base_observations(&self) -> &'a [RuntimeObservationReport] {
        self.base_observations
    }

    #[must_use]
    pub const fn language(&self) -> ReviewLanguage {
        self.language
    }

    /// Computes the deterministic head-independent cache key for freezing/reusing derived expectations.
    ///
    /// # Errors
    /// Returns a serialization error if canonical JSON encoding fails.
    pub fn cache_key(&self) -> Result<ExpectationCacheKey, serde_json::Error> {
        let contract_digest = canonical_sha256(&(self.profile_name, self.operation_contract))?;
        let base_digest = canonical_sha256(self.base_observations)?;
        let cache_digest = canonical_sha256(&(
            &self.requirements.document_sha256,
            &contract_digest,
            &base_digest,
            ORACLE_BUILDER_VERSION,
        ))?;
        Ok(ExpectationCacheKey {
            requirements_sha256: self.requirements.document_sha256.clone(),
            contract_digest,
            base_digest,
            builder_version: ORACLE_BUILDER_VERSION,
            cache_digest,
        })
    }
}

/// Deterministic cache key proving two runs with identical requirements, operation contract, and
/// `DIFF_BASE` inputs reuse the exact same frozen expectations regardless of `HEAD`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExpectationCacheKey {
    pub requirements_sha256: Sha256Digest,
    pub contract_digest: Sha256Digest,
    pub base_digest: Sha256Digest,
    pub builder_version: u32,
    pub cache_digest: Sha256Digest,
}

impl ExpectationCacheKey {
    /// Storage artifact role under which the frozen [`FrozenExpectationSet`] is persisted.
    #[must_use]
    pub fn storage_role(&self) -> String {
        format!("expectations/{}", self.cache_digest.hex())
    }
}

/// Whether `DIFF_BASE` must support the checked operation or may lack a brand-new endpoint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BaselineMode {
    #[default]
    Required,
    OptionalForNewOperation,
}

/// Single field-scoped expectation paired with its role (`TaskRequirement` vs `RegressionInvariant`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaggedExpectation {
    pub expectation_id: String,
    pub role: ExpectationRole,
    pub field_label: String,
    pub expectation: RuntimeExpectation,
}

/// One validated executable scenario derived from a cited task requirement criterion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DerivedRequirementScenario {
    pub criterion_id: String,
    pub source_lines: LineRange,
    pub supporting_excerpt: String,
    #[serde(default)]
    pub baseline_mode: BaselineMode,
    pub typed_plan: TypedCheckPlan,
    pub expectations: Vec<TaggedExpectation>,
}

/// Criterion that could not yield a valid executable scenario, with a machine-readable reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RejectedCriterion {
    pub criterion_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_lines: Option<LineRange>,
    pub reason_code: String,
    pub detail: String,
}

/// Immutable, versioned expectation set frozen BEFORE any `HEAD` code or observation is inspected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FrozenExpectationSet {
    pub schema_version: SchemaVersion,
    pub builder_version: u32,
    pub cache_digest: Sha256Digest,
    pub requirements_sha256: Sha256Digest,
    pub profile_name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub derived_scenarios: Vec<DerivedRequirementScenario>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejected_criteria: Vec<RejectedCriterion>,
}
