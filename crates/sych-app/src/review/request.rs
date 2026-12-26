//! What one review is asked to do, whoever asks: `sych review`, a server job or an eval case.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use sych_adapters::execution::IsolatedRunner;
use sych_adapters::github::Secret;
use sych_core::analysis::{Discovered, PriorRevisionContext};
use sych_core::config::{CheckRequest, Execution, RuleException, RunMode};
use sych_core::eval_quality::VerificationStageCase;
use sych_core::kept_checks::KeptCheck;
use sych_core::{
    CiCheckRun, ReviewDepthMode, ReviewTarget, RoutingBudget, RunId, SnapshotHeadKind,
};

use super::Gate;
use crate::args::{Comparison, ContinueTarget, ModelSelection, Switch};
use crate::quality::scripted_provider::ScriptedProvider;

pub struct Request {
    pub comparison: Comparison,
    pub head_kind: SnapshotHeadKind,
    /// A project review: the whole head (or `paths`) against the empty tree, with
    /// `comparison.base` the committed revision whose policy is trusted.
    pub project: Option<Vec<String>>,
    /// Earlier project review to compare against (`--compare RUN`); `None` compares with the
    /// latest matching project review in the store.
    pub compare: Option<RunId>,
    /// Earlier project review to extend (`--continue [RUN]`) to the next-ranked unreviewed files.
    pub continue_project: Option<ContinueTarget>,
    /// Optional override for selected project review unit count (defaults to `DEFAULT_PROJECT_UNITS`).
    pub project_max_units: Option<usize>,
    /// Server config; engine defaults when `None`.
    pub config: Option<PathBuf>,
    /// `None` lets the CLI review use the trusted config's default selector.
    pub models: Option<ModelSelection>,
    /// Scripted evidence and assessments for the fake adapter.
    pub fake_responses: Option<PathBuf>,
    /// The policy of this revision instead of the target tip's.
    pub policy_ref: Option<String>,
    pub semantic: Switch,
    /// CI reports to import, as files: author claims, not authenticated CI.
    pub ci_facts: Vec<PathBuf>,
    pub ci_manifest: Option<PathBuf>,
    /// Only these execution profiles, instead of every allowed one.
    pub checks: Vec<CheckRequest>,
    /// Execution profiles of one eval case instead of the server's.
    pub execution: Option<Execution>,
    /// Optional runner seam override for deterministic tests; production always uses Docker.
    pub isolated_runner: Option<Arc<dyn IsolatedRunner>>,
    /// Cooperative cancellation flag checked between and during isolated execution rounds.
    pub cancel_flag: Option<Arc<AtomicBool>>,
    /// Active repository kept regression checks eligible for discovery-independent replay (`#362`).
    pub kept_checks: Vec<KeptCheck>,
    /// The extra high-risk search; only `eval measure` turns it off, for baseline B.
    pub risk_audit: bool,
    /// Candidate verification; only `eval measure` turns it off, for baseline A.
    pub verify: bool,
    /// Reports a server run fetched from authenticated CI, already normalized.
    pub ci_imported: Vec<sych_core::CiFacts>,
    /// Normalized GitHub check runs and GitLab job results attached to this run.
    pub ci_checks: Vec<CiCheckRun>,
    /// Fetch and normalize remote GitHub check runs or GitLab jobs for a remote CLI target.
    pub fetch_ci_checks: Switch,
    /// Read-only remote provider metadata for fetching CI checks after pinning target-tip policy.
    pub remote_ci: Option<RemoteCiContext>,
    /// Expected reports that are not evidence, as `CiGap` text; each keeps coverage partial.
    pub ci_gaps: Vec<String>,
    /// Scoped waivers recorded on the server, as `(rule id, exception)`; they lower the risk
    /// decision and never rewrite a status.
    pub waivers: Vec<(String, RuleException)>,
    /// Where the review runs: a server run never uses a provider allowed only locally (such as
    /// a personal subscription sign-in).
    pub run_mode: RunMode,
    /// A `deep` manual server run: roles start at `models.deep_roles`.
    pub deep: bool,
    /// The run whose checkpoints may be reused.
    pub parent: Parent,
    /// What the review does once planned, before the first model call.
    pub gate: Gate,
    /// `eval measure --replay`: discoveries of an earlier run to verify again, instead of a
    /// new search.
    pub replay: Option<Vec<Discovered>>,
    /// `eval measure --stage verification --stage-input`: fixed symbolic candidates resolved
    /// against this case's pinned snapshot and replayed through the production verifier with
    /// zero discovery calls.
    pub verification_stage_case: Option<VerificationStageCase>,
    /// Offline deterministic provider for zero-credential stage evaluation (`eval measure`).
    pub scripted_provider: Option<Arc<ScriptedProvider>>,
    /// The author's description of the change, instead of its commit messages.
    pub intent_file: Option<PathBuf>,
    /// Explicit Markdown task requirements checklist or numbered criteria to verify (`#363`).
    pub requirements_file: Option<PathBuf>,
    /// Author description of the change (such as a pull request's title and body), used instead
    /// of commit messages when `intent_file` is unset.
    pub intent: Option<String>,
    /// Remote provider target metadata recorded on the run and rendered reports.
    pub target: Option<ReviewTarget>,
    /// Remote repository identity (`github:<connection>:<owner>/<repo>`) for snapshot pinning.
    pub remote_repository: Option<String>,
    /// Symbolic target ref name (e.g. `main`) when `comparison.base` is a raw commit SHA.
    pub target_ref: Option<String>,
    /// Symbolic head ref name (e.g. `feat/x`) when `comparison.head` is a raw commit SHA.
    pub head_ref: Option<String>,
    /// Local CLI override for `.sych/config.yaml` `schema_lint.enabled`.
    pub schema_lint: Option<Switch>,
    /// Local CLI live read-only database DSN for schema linting.
    pub db_dsn: Option<String>,
    /// Local CLI explicit application model manifest JSON for schema linting.
    pub db_model_manifest: Option<PathBuf>,
    /// `owner/name` of the repository on a server run, used to enforce `schema_lint.connections` allowlists.
    pub repository_full_name: Option<String>,
    /// Prior revision findings and dismissed rationales of the same change (server runs).
    pub prior_revision: PriorRevisionContext,
    /// Explicit review depth override (`--depth`).
    pub depth: Option<ReviewDepthMode>,
    /// Explicit per-run budget cap override (`--max-cost-micro-usd`, `--max-attempts`).
    pub budget_override: Option<RoutingBudget>,
}

impl Request {
    /// A local review of `comparison` with everything else at its default: semantic facts on,
    /// the whole pipeline, no imported CI, waivers or parent.
    pub fn new(comparison: Comparison, models: Option<ModelSelection>) -> Self {
        Self {
            comparison,
            head_kind: SnapshotHeadKind::Committed,
            project: None,
            compare: None,
            continue_project: None,
            project_max_units: None,
            config: None,
            models,
            fake_responses: None,
            policy_ref: None,
            semantic: Switch::On,
            ci_facts: Vec::new(),
            ci_manifest: None,
            checks: Vec::new(),
            execution: None,
            isolated_runner: None,
            cancel_flag: None,
            kept_checks: Vec::new(),
            risk_audit: true,
            verify: true,
            ci_imported: Vec::new(),
            ci_checks: Vec::new(),
            fetch_ci_checks: Switch::Off,
            remote_ci: None,
            ci_gaps: Vec::new(),
            waivers: Vec::new(),
            run_mode: RunMode::PersonalLocal,
            deep: false,
            parent: Parent::None,
            gate: Gate::Run,
            replay: None,
            verification_stage_case: None,
            scripted_provider: None,
            intent_file: None,
            requirements_file: None,
            intent: None,
            target: None,
            remote_repository: None,
            target_ref: None,
            head_ref: None,
            schema_lint: None,
            db_dsn: None,
            db_model_manifest: None,
            repository_full_name: None,
            prior_revision: PriorRevisionContext::default(),
            depth: None,
            budget_override: None,
        }
    }
}

/// Read-only remote API coordinates used to fetch GitHub check runs or GitLab pipeline jobs
/// for local remote targets (`#214`/`#215`) when `--ci-checks` or `ci.expected_checks` is set.
#[derive(Clone)]
pub struct RemoteCiContext {
    pub provider: sych_core::CiProvider,
    pub host: String,
    pub api_base: String,
    pub clone_url: String,
    pub fetch_user: &'static str,
    pub repository: String,
    pub owner: String,
    pub repo: String,
    pub project_id: Option<u64>,
    pub pull_number: Option<u64>,
    pub token: Option<Secret>,
}

/// The earlier run whose model answers a review may reuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Parent {
    /// The latest completed run of the change: `sych review` without `--parent` or `--fresh`.
    /// Only a local CLI review looks it up; elsewhere it names none.
    Latest,
    /// `--fresh`: none.
    None,
    /// A successor server run's parent, or `--parent RUN`.
    Run(RunId),
}

impl Parent {
    /// The run named so far; `Latest` names none until a local review looks it up.
    pub const fn run(self) -> Option<RunId> {
        match self {
            Self::Run(run) => Some(run),
            Self::Latest | Self::None => None,
        }
    }
}
