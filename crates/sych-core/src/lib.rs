//! Sych domain contracts. No HTTP, SQL or model SDK dependencies.

pub mod analysis;
pub mod api;
pub mod architecture;
pub mod bootstrap;
pub mod broker;
mod ci;
pub mod config;
pub mod db_schema;
pub mod deploy;
pub mod deploy_context;
pub mod depth;
pub mod effects;
pub mod error_contract;
pub mod eval_quality;
mod evidence;
pub mod expectation_oracle;
mod finding;
mod freeze;
mod generic;
pub mod handoff;
pub mod invariants;
pub mod kept_checks;
pub use generic::{generic_rule_ids, is_migration_path, is_test_path};
mod glob;
mod hash;
pub mod kubernetes;
pub mod learn;
pub mod lineage;
mod lint;
mod manifest;
mod migration;
pub use migration::{SchemaChange, SchemaRef, schema_changes};
pub mod model;
mod obligation;
mod path_class;
mod plan;
mod policy;
mod primitives;
pub mod project_history;
pub mod project_review;
pub mod publication;
mod reduce;
mod report_view;
pub mod requirements;
mod result;
pub mod revision_link;
pub mod rule_checks;
pub mod runtime_decision;
pub mod runtime_dispatch;
pub mod runtime_env;
pub mod runtime_obs;
pub mod scan;
pub mod schedule;
pub mod schema;
pub mod scm;
mod secrets;
mod semantic;
mod snapshot;
mod status;
pub mod suggest;
mod syntax;
pub mod terraform;
pub mod tour;
pub mod tracked_findings;
pub mod typed_checks;
mod version;

pub use ci::*;
pub use depth::{
    BudgetExhaustedPolicy, ChangeClass, DEEP_MIN_ATTEMPTS, DepthInput, DepthPlan, ReviewDepthMode,
    ReviewDepthSettings, ReviewRouting, RoutingBudget, SkippedCheck, VerificationFallbackPolicy,
};
pub use evidence::*;
pub use finding::*;
pub use freeze::*;
pub use glob::glob_match;
pub use hash::{canonical_json, canonical_sha256, derived_uuid, sha256};
pub use lint::{LintFacts, findings as lint_findings};
pub use manifest::*;
pub use obligation::*;
pub use path_class::{PathClass, classify};
pub use plan::*;
pub use policy::*;
pub use primitives::*;
pub use project_history::{HistoryCounts, HistoryFinding, HistoryStatus, ProjectHistory};
pub use project_review::{
    CarriedFile, FileChurn, ProjectReviewMeta, ProjectSynthesis, SelectedFile, SelectionSignals,
    SynthesisTheme,
};
pub use reduce::*;
pub use report_view::*;
pub use result::*;
pub use revision_link::{
    PriorAdviceClaim, RevisionContinuityCounts, RevisionLink, RevisionRelation,
};
pub use secrets::{Redactor, holds_secret, is_secret_path, redact};
pub use semantic::*;
pub use snapshot::*;
pub use status::*;
pub use syntax::*;
pub use version::{DecodeError, SCHEMA_VERSION, SchemaVersion, decode};
