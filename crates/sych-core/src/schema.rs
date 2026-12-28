//! JSON Schemas generated from the DTOs, the single source of truth.

use crate::deploy::{DeploymentModel, TransitionMatrix};
use crate::handoff::Handoff;
use crate::tour::TourArtifact;
use schemars::{JsonSchema, Schema, schema_for};

use crate::broker::ContextPackets;
use crate::db_schema::{DbModelManifest, DbSchemaReport, DbSchemaSnapshot};
use crate::eval_quality::{EvalComparisonDocument, EvalStageInput, EvalThresholds};
use crate::expectation_oracle::FrozenExpectationSet;
use crate::kept_checks::{KeptCheck, KeptCheckReplayResult};
use crate::requirements::RequirementsReport;
use crate::runtime_decision::{RuntimeDecision, SavedRoundSequence};
use crate::runtime_dispatch::{AssignmentResultEnvelope, CheckAssignment};
use crate::runtime_env::{EnvironmentRecipe, EnvironmentTemplateRecord};
use crate::runtime_obs::{ObservationComparison, RuntimeObservationReport};
use crate::typed_checks::TypedCheckPlan;

use crate::{
    DiffManifest, Evidence, EvidenceManifest, ExternalInputManifest, PolicySnapshot, ReportView,
    ReviewResult, RunFacts, SemanticFacts, SourceSnapshot,
};

fn with_name<T: JsonSchema>(name: &'static str) -> (&'static str, Schema) {
    (name, schema_for!(T))
}

/// `(file stem, schema)` for every external versioned document.
pub fn document_schemas() -> [(&'static str, Schema); 34] {
    [
        with_name::<SourceSnapshot>("source-snapshot"),
        with_name::<DiffManifest>("diff-manifest"),
        with_name::<PolicySnapshot>("policy-snapshot"),
        with_name::<Evidence>("evidence"),
        with_name::<ExternalInputManifest>("external-input-manifest"),
        with_name::<EvidenceManifest>("evidence-manifest"),
        with_name::<ReviewResult>("review-result"),
        with_name::<SemanticFacts>("semantic-facts"),
        with_name::<ContextPackets>("context-packets"),
        with_name::<RunFacts>("run-facts"),
        with_name::<DeploymentModel>("deployment-model"),
        with_name::<TransitionMatrix>("transition-matrix"),
        with_name::<TourArtifact>("tour-artifact"),
        with_name::<Handoff>("handoff"),
        with_name::<DbSchemaSnapshot>("db-schema-snapshot"),
        with_name::<DbModelManifest>("db-model-manifest"),
        with_name::<DbSchemaReport>("db-schema-report"),
        with_name::<ReportView>("report-view"),
        with_name::<EvalStageInput>("eval-stage-input"),
        with_name::<EvalThresholds>("eval-thresholds"),
        with_name::<EvalComparisonDocument>("eval-comparison"),
        with_name::<RuntimeObservationReport>("runtime-observation"),
        with_name::<ObservationComparison>("observation-comparison"),
        with_name::<RuntimeDecision>("runtime-decision"),
        with_name::<SavedRoundSequence>("saved-round-sequence"),
        with_name::<KeptCheck>("kept-check"),
        with_name::<KeptCheckReplayResult>("kept-check-replay-result"),
        with_name::<TypedCheckPlan>("typed-check-plan"),
        with_name::<RequirementsReport>("requirements-report"),
        with_name::<FrozenExpectationSet>("frozen-expectation-set"),
        with_name::<EnvironmentRecipe>("environment-recipe"),
        with_name::<EnvironmentTemplateRecord>("environment-template"),
        with_name::<CheckAssignment>("check-assignment"),
        with_name::<AssignmentResultEnvelope>("assignment-result-envelope"),
    ]
}
