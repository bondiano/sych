//! The review pipeline: snapshot, trusted policy, facts, plan, context packets, model or fake
//! analysis, reduce and a durable result.

use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{fs, io, mem};

use anyhow::Context;

use sych_adapters::execution::{self, CapturedArtifact, DockerRunner};
use sych_adapters::git::{LocalHead, LocalSnapshot};
use sych_adapters::{error_contract, invariants, rule_checks as adapter_checks, syntax};
use sych_core::analysis::Discovered;
use sych_core::analysis::intent::{clean_intent, strip_intent_controls};
use sych_core::architecture::ArchitectureFacts;
use sych_core::broker::{Limits, RelatedContext};
use sych_core::config::{
    ArchitectureSettings, Budgets, EffectiveConfig, PolicyFiles, PolicyInput, ReviewProfile, Role,
    RuleException, ServerConfig, ServerInput, policy_diff,
};
use sych_core::invariants::InvariantFacts;
use sych_core::kept_checks::KeptCheckReplayResult;
use sych_core::model::{
    AttemptRecord, Limits as ModelLimits, PROJECT_REVIEW_ROLES, Purpose, REVIEW_ROLES,
};
use sych_core::project_review::{ScipFileSignal, scip_signals};
use sych_core::requirements::{
    MAX_REQUIREMENTS_FILE_BYTES, RequirementsDocument, parse_requirements_markdown,
};
use sych_core::rule_checks::{RuleCheckFacts, RuleChecksInput, ScipProject, evaluate_rule_checks};
use sych_core::runtime_decision::RuntimeDecision;
use sych_core::runtime_obs::ObservationComparison;
use sych_core::scan::scan;
use sych_core::{
    Candidate, CiFacts, Coverage, Evidence, FileChange, PolicySnapshot, PolicySource,
    Recommendation, Redactor, ReviewResult, RunFacts, SchemaVersion, SnapshotHeadKind, SourceSide,
    SyntaxFacts, Timestamp, is_migration_path, plan, redact,
};
use sych_core::{deploy, effects};
use sych_storage::{RunHandle, StoreConfig};
use tokio::sync::watch;

use crate::analysis::{DiscoveryScope, HeadFork};
use crate::args::{ExitPolicy, ModelSelection, Switch};
use crate::backend::{self, ResolveError, Routing};
use crate::errors::{EXIT_INCOMPLETE, EXIT_VIOLATION, Failure};
use crate::fake::{FakeResponses, Scripted};
use crate::quality::scripted_provider::scripted_routing;
use crate::render::{PolicyReview, Report};
use crate::{ci, config, semantic, snapshot, storage};

mod checkpoints;
mod ci_remote;
mod ci_reuse;
mod db_schema;
mod estimate;
mod eval_helpers;
mod expectation_oracle;
mod gaps;
mod kept_checks;
mod outcome;
mod persist;
mod project;
mod project_history;
mod request;
mod routing;
mod schema;
mod session;
mod usage;

pub use estimate::{Estimate, EstimateScope, Gate, LeftOut, one_call, text as estimate_text};
pub use request::{Parent, RemoteCiContext, Request};
use session::{Session, Stopped};

/// Strict mode: a significant violation (10) outranks incomplete scope (11).
pub fn exit_code(policy: ExitPolicy, result: &ReviewResult) -> ExitCode {
    match policy {
        ExitPolicy::Strict if result.recommendation == Recommendation::AttentionRequired => {
            ExitCode::from(EXIT_VIOLATION)
        }
        ExitPolicy::Strict if result.coverage != Coverage::CompleteForScope => {
            ExitCode::from(EXIT_INCOMPLETE)
        }
        _ => ExitCode::SUCCESS,
    }
}

/// Effective config from the server config and the policy at the target tip, or at
/// `--policy-ref` for an explicit run; the head's policy files are returned only for the diff.
fn trusted_config(
    args: &Request,
    snap: &LocalSnapshot,
) -> anyhow::Result<(EffectiveConfig, PolicyFiles, PolicyFiles, PolicySource)> {
    let server = config::read_server(args.config.as_deref())?;
    let (ref_name, commit, trusted) = match &args.policy_ref {
        Some(rev) => {
            let (commit, files) = snap.policy_files_at(rev)?;
            (rev.clone(), commit, files)
        }
        None => (
            snap.snapshot
                .target_ref
                .clone()
                .unwrap_or_else(|| args.comparison.base.clone()),
            snap.snapshot.target_tip.clone(),
            snap.policy_files(SourceSide::TargetTip)?,
        ),
    };
    let head = snap.policy_files(SourceSide::Head)?;
    let server_origin = args
        .config
        .as_ref()
        .map_or_else(|| "<engine defaults>".into(), |p| p.display().to_string());
    let effective = EffectiveConfig::build(
        &ServerInput {
            origin: &server_origin,
            text: server.as_deref(),
        },
        &PolicyInput {
            origin: &format!("{ref_name}@{commit}"),
            files: &trusted,
        },
    )
    .map_err(|errors| Failure::config(&errors))
    .with_context(|| format!("trusted policy at `{ref_name}` is invalid"))?;
    Ok((
        effective,
        trusted,
        head,
        PolicySource::TrustedRef { ref_name, commit },
    ))
}

fn migration_changed(file: &FileChange) -> bool {
    [&file.old, &file.new]
        .into_iter()
        .flatten()
        .any(|side| is_migration_path(side.path.as_str()))
}

/// Facts, rule-check facts, SCIP selection signals, derived and external evidence, CI gaps,
/// kept-check replay outputs, and captured browser artifacts.
type Collected = (
    RunFacts,
    RuleCheckFacts,
    BTreeMap<String, ScipFileSignal>,
    Vec<Evidence>,
    Vec<Evidence>,
    Vec<String>,
    Vec<KeptCheckReplayResult>,
    Vec<sych_core::Finding>,
    Vec<CapturedArtifact>,
);

struct CollectedExecution {
    facts: Vec<CiFacts>,
    comparisons: Vec<ObservationComparison>,
    decisions: Vec<RuntimeDecision>,
    browser_artifacts: Vec<CapturedArtifact>,
    ci_gaps: Vec<String>,
}

fn collect_execution_ci(
    args: &Request,
    snap: &LocalSnapshot,
    effective: &EffectiveConfig,
    routed: &mut routing::RoutedPlan,
    options: FactOptions<'_>,
) -> CollectedExecution {
    let profiles = args
        .execution
        .as_ref()
        .unwrap_or(&effective.server.execution);
    let (facts, comparisons, decisions, browser_artifacts, refused, attempted) =
        match (&routed.execution, options.allow_execution) {
            (routing::ExecutionPlan::Run(checks), true) if args.comparison.fork => {
                let refused = execution::refused_for_fork(profiles, checks);
                let attempted = refused.len();
                (
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    refused,
                    attempted,
                )
            }
            (routing::ExecutionPlan::Run(checks), true) => {
                let attempted = execution::selected_checks(profiles, checks).len();
                let runner = args.isolated_runner.as_deref().unwrap_or(&DockerRunner);
                let out = execution::run_profiles_with_cancel(
                    snap,
                    profiles,
                    checks,
                    options.redactor,
                    runner,
                    Some(options.cancel_flag),
                );
                (
                    out.facts,
                    out.comparisons,
                    out.decisions,
                    out.browser_artifacts,
                    out.gaps,
                    attempted,
                )
            }
            _ => (
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                0,
            ),
        };
    let succeeded = attempted.saturating_sub(refused.len());
    routing::apply_execution_outcome(args, effective, succeeded, &refused, routed);
    let ci_gaps = args
        .ci_gaps
        .iter()
        .cloned()
        .chain(refused.iter().map(ToString::to_string))
        .collect();
    CollectedExecution {
        facts,
        comparisons,
        decisions,
        browser_artifacts,
        ci_gaps,
    }
}

/// Flags steering optional fact-collection stages in [`derived_facts`].
#[derive(Clone, Copy)]
struct FactOptions<'a> {
    allow_execution: bool,
    need_project_scip: bool,
    redactor: &'a Redactor,
    cancel_flag: &'a AtomicBool,
}

fn collect_architecture_facts(
    args: &Request,
    snap: &LocalSnapshot,
    effective: &EffectiveConfig,
    routed: &routing::RoutedPlan,
    need_scip: bool,
) -> anyhow::Result<(Vec<ArchitectureFacts>, Vec<ScipProject>)> {
    if routed.facts.architecture {
        semantic::collect_architecture_with_scip(
            snap,
            &effective.server.tooling,
            &effective.repository.config.architecture,
            &effective.repository.config.review.fixture_paths,
            // The architecture pass already built the HEAD model. Keep it for discovery
            // even when no deterministic rule needs it.
            need_scip
                || (args.project.is_none()
                    && effective.repository.config.context.graph_depth_initial > 0),
        )
    } else if need_scip && args.semantic == Switch::On {
        let scip_only = ArchitectureSettings {
            enabled: false,
            ..effective.repository.config.architecture.clone()
        };
        semantic::collect_architecture_with_scip(
            snap,
            &effective.server.tooling,
            &scip_only,
            &effective.repository.config.review.fixture_paths,
            true,
        )
    } else {
        Ok((Vec::new(), Vec::new()))
    }
}

fn collect_remote_ci_checks(
    args: &Request,
    snap: &LocalSnapshot,
    effective: &EffectiveConfig,
    ci_checks: &mut Vec<sych_core::CiCheckRun>,
    ci_gaps: &mut Vec<String>,
    now: Timestamp,
) {
    let Some(remote_ci) = &args.remote_ci else {
        return;
    };
    if args.project.is_some() || matches!(args.gate, Gate::Estimate) {
        return;
    }

    if args.fetch_ci_checks == Switch::On
        || !effective.repository.config.ci.expected_checks.is_empty()
    {
        let (remote_checks, remote_gaps) = ci_remote::collect_remote_checks(
            remote_ci,
            snap,
            &args.comparison.repo,
            &effective.repository.config.ci.expected_checks,
            now,
        );
        ci_checks.extend(remote_checks);
        ci_gaps.extend(remote_gaps.into_iter().map(|g| g.to_string()));
    }
}

fn collect_invariants(
    args: &Request,
    snap: &LocalSnapshot,
    effective: &EffectiveConfig,
    routed: &routing::RoutedPlan,
    facts: &RunFacts,
) -> Option<Box<InvariantFacts>> {
    if routed.facts.invariants != Switch::On || args.project.is_some() {
        return None;
    }

    invariants::collect(&invariants::CollectInput {
        snapshot: snap,
        settings: &effective.repository.config.invariants,
        syntax: &facts.syntax,
        semantic: &facts.semantic,
        ledger: &facts.ledger,
        ci: &facts.ci,
        ci_checks: &facts.ci_checks,
        fixture_paths: &effective.repository.config.review.fixture_paths,
    })
    .map(Box::new)
}

fn collect_kept_checks(
    args: &Request,
    snap: &LocalSnapshot,
    effective: &EffectiveConfig,
    options: FactOptions<'_>,
) -> kept_checks::KeptReplayOutput {
    if !options.allow_execution || args.project.is_some() || args.kept_checks.is_empty() {
        return kept_checks::KeptReplayOutput::default();
    }

    let profiles = args
        .execution
        .as_ref()
        .unwrap_or(&effective.server.execution);
    let runner = args.isolated_runner.as_deref().unwrap_or(&DockerRunner);
    kept_checks::run_relevant(&kept_checks::KeptReplayInput {
        snapshot: snap,
        execution: profiles,
        fork: args.comparison.fork,
        checks: &args.kept_checks,
        redactor: options.redactor,
        runner,
        cancel: Some(options.cancel_flag),
    })
}

struct CollectedAllCi {
    ci: Vec<CiFacts>,
    ci_checks: Vec<sych_core::CiCheckRun>,
    exec_ci: CollectedExecution,
    kept_results: Vec<KeptCheckReplayResult>,
    kept_findings: Vec<sych_core::Finding>,
}

fn collect_all_ci(
    args: &Request,
    snap: &LocalSnapshot,
    effective: &EffectiveConfig,
    routed: &mut routing::RoutedPlan,
    options: FactOptions<'_>,
    now: Timestamp,
) -> anyhow::Result<CollectedAllCi> {
    let mut ci = ci::import(snap, &args.ci_facts, args.ci_manifest.as_deref())?;
    ci.extend(args.ci_imported.iter().cloned());
    // Off unless the server allows profiles and the routed depth requests execution;
    // a refused or failed check is a task gap (never launched during `--estimate`).
    let mut exec_ci = collect_execution_ci(args, snap, effective, routed, options);
    ci.extend(mem::take(&mut exec_ci.facts));
    let kept_out = collect_kept_checks(args, snap, effective, options);
    ci.extend(kept_out.ci_facts);
    exec_ci.comparisons.extend(kept_out.comparisons);
    exec_ci.decisions.extend(kept_out.decisions);
    exec_ci.ci_gaps.extend(kept_out.gaps);
    let mut ci_checks = args.ci_checks.clone();
    collect_remote_ci_checks(
        args,
        snap,
        effective,
        &mut ci_checks,
        &mut exec_ci.ci_gaps,
        now,
    );
    Ok(CollectedAllCi {
        ci,
        ci_checks,
        exec_ci,
        kept_results: kept_out.results,
        kept_findings: kept_out.findings,
    })
}

/// Semantic (optional) and syntax facts of the snapshot with the evidence derived from them.
/// Imported CI reports come back as external evidence.
fn derived_facts(
    args: &Request,
    snap: &LocalSnapshot,
    effective: &EffectiveConfig,
    syntax: Vec<SyntaxFacts>,
    routed: &mut routing::RoutedPlan,
    options: FactOptions<'_>,
    now: Timestamp,
) -> anyhow::Result<Collected> {
    let CollectedAllCi {
        ci,
        ci_checks,
        exec_ci,
        kept_results,
        kept_findings,
    } = collect_all_ci(args, snap, effective, routed, options, now)?;

    let need_scip =
        adapter_checks::needs_scip(&effective.repository.rules) || options.need_project_scip;
    // Project reviews collect LSP facts only for the selected files, after selection and estimate.
    let facts = if routed.facts.semantic && args.project.is_none() {
        semantic::collect_facts(snap, &effective.server.tooling)?
    } else {
        Vec::new()
    };
    let lint = match args.semantic {
        Switch::On => semantic::collect_lint(snap, &effective.server.tooling)?,
        Switch::Off => Vec::new(),
    };
    let (architecture, scip_projects) =
        collect_architecture_facts(args, snap, effective, routed, need_scip)?;
    let scip_map = if options.need_project_scip {
        scip_signals(&scip_projects)
    } else {
        BTreeMap::new()
    };
    let effects = &effective.repository.effects;
    let deploy_context = if args.project.is_none() {
        semantic::collect_deploy_context(
            snap,
            &effective.repository.config.deploy_context,
            &scip_projects,
            &lint,
            &ci,
            &effective.repository.config.review.fixture_paths,
            &effective.server.tooling,
            args.semantic,
        )
    } else {
        None
    };
    let rule_check_facts =
        adapter_checks::collect(snap, &effective.repository.rules, scip_projects);
    let ledger = effects::ledger(
        &snap.snapshot.id,
        &snap.manifest,
        &syntax,
        &facts,
        effects::bindings(effects, &snap.manifest),
    );
    let (db_schema, db_derived, db_external) =
        db_schema::collect_evidence(args, snap, effective, &ci, now)?;
    let error_contracts = if routed.facts.error_contracts {
        error_contract::collect(
            snap,
            &effective.repository.config.error_contracts,
            &syntax,
            &facts,
            &lint,
            &ci,
        )
    } else {
        None
    };
    let mut facts = RunFacts {
        schema_version: SchemaVersion,
        semantic: facts,
        syntax,
        ci,
        ci_checks,
        ledger,
        lint,
        architecture,
        db_schema,
        error_contracts,
        deploy_context,
        invariants: None,
        runtime_comparisons: exec_ci.comparisons,
        runtime_decisions: exec_ci.decisions,
        schema_refs: schema::schema_refs(snap),
    };
    facts.invariants = collect_invariants(args, snap, effective, routed, &facts);
    let (derived, external) =
        build_run_evidence(snap, effective, &facts, db_derived, db_external, now)?;
    Ok((
        facts,
        rule_check_facts,
        scip_map,
        derived,
        external,
        exec_ci.ci_gaps,
        kept_results,
        kept_findings,
        exec_ci.browser_artifacts,
    ))
}

fn build_run_evidence(
    snap: &LocalSnapshot,
    effective: &EffectiveConfig,
    facts: &RunFacts,
    db_derived: Vec<Evidence>,
    db_external: Vec<Evidence>,
    now: Timestamp,
) -> anyhow::Result<(Vec<Evidence>, Vec<Evidence>)> {
    let derived = facts
        .semantic
        .iter()
        .map(|f| f.to_evidence(&snap.snapshot, now))
        .chain(
            facts
                .syntax
                .iter()
                .map(|f| f.to_evidence(&snap.snapshot, now)),
        )
        .chain(facts.ledger.to_evidence(&snap.snapshot, now).transpose())
        .chain(
            facts
                .lint
                .iter()
                .map(|f| f.to_evidence(&snap.snapshot, now)),
        )
        .chain(
            facts
                .architecture
                .iter()
                .map(|f| f.to_evidence(&snap.snapshot, now)),
        )
        .chain(db_derived.into_iter().map(Ok))
        .chain(
            facts
                .error_contracts
                .as_ref()
                .map(|ec| ec.to_evidence(&snap.snapshot, now)),
        )
        .chain(
            facts
                .deploy_context
                .as_ref()
                .map(|dc| dc.to_evidence(&snap.snapshot, now)),
        )
        .chain(
            facts
                .invariants
                .as_deref()
                .map(|inv| inv.to_evidence(&snap.snapshot, now)),
        )
        // The MIG obligations cite it; they exist only when a migration path changed.
        .chain(snap.manifest.files.iter().any(migration_changed).then(|| {
            deploy::matrix(effective.repository.deployment.as_ref())
                .to_evidence(&snap.snapshot, now)
        }))
        .collect::<Result<Vec<_>, _>>();
    let external = facts
        .ci
        .iter()
        .map(|f| f.to_evidence(&snap.snapshot, now))
        .chain(
            facts
                .ci_checks
                .iter()
                .map(|c| c.to_evidence(&snap.snapshot, now)),
        )
        .chain(db_external.into_iter().map(Ok))
        .collect::<Result<Vec<_>, _>>();
    let hashed = derived.and_then(|d| external.map(|e| (d, e)));
    hashed.map_err(|err| Failure::no_result(format!("cannot hash facts: {err}")).into())
}

/// The routing of `--models`, resolved with its credentials; `None` for `fake`.
fn model_profile(
    args: &Request,
    fake_responses: bool,
    server: &ServerConfig,
    deep: bool,
) -> anyhow::Result<Option<Routing>> {
    if let Some(scripted) = &args.scripted_provider {
        let roles: &[Role] = if args.project.is_some() {
            &PROJECT_REVIEW_ROLES
        } else {
            &REVIEW_ROLES
        };
        let routing = scripted_routing(server, scripted.clone(), roles).map_err(|e| match e {
            ResolveError::Invalid(e) => Failure::invalid(redact(&e)),
            ResolveError::Credentials(e) => Failure::permission(e),
        })?;
        return Ok(Some(routing));
    }

    let models = ModelSelection::for_review(args.models.as_ref(), server.default_models.as_deref());
    let selected = match &models {
        ModelSelection::Fake => return Ok(None),
        ModelSelection::Roles => None,
        ModelSelection::Profile(name) => Some(name.as_str()),
    };
    let config = args
        .config
        .as_deref()
        .ok_or_else(|| Failure::invalid("a real model profile needs --config".to_owned()))?;
    if fake_responses {
        return Err(Failure::invalid("--fake-responses only works with --models fake").into());
    }

    let (roles, panel_scope): (&[Role], backend::PanelScope) = if args.project.is_some() {
        (&PROJECT_REVIEW_ROLES, backend::PanelScope::Project)
    } else {
        (&REVIEW_ROLES, backend::PanelScope::Change)
    };
    let routing = backend::routing_for(
        config,
        server,
        selected,
        deep,
        args.run_mode,
        roles,
        panel_scope,
    )
    .map_err(|e| match e {
        ResolveError::Invalid(e) => Failure::invalid(redact(&e)),
        ResolveError::Credentials(e) => Failure::permission(e),
    })?;
    Ok(Some(routing))
}

/// Where a review's run lives: a new local run, or a server run a worker claimed.
enum Target {
    Local {
        /// A remote target's URL; a local comparison is keyed by its pinned refs.
        change_key: Option<String>,
        kind: LocalRun,
        local_head: Option<LocalHead>,
    },
    /// Every write carries `run.fence`; the run stops when `cancel` turns true or drops.
    Claimed {
        run: RunHandle,
        cancel: watch::Receiver<bool>,
    },
}

enum LocalRun {
    Evaluation,
    ConfiguredCli,
    DefaultCli,
}

impl Target {
    fn local(args: &Request, kind: LocalRun, local_head: Option<LocalHead>) -> Self {
        Self::Local {
            change_key: args.target.as_ref().map(|t| t.url.clone()),
            kind,
            local_head,
        }
    }

    fn is_local_cli(&self) -> bool {
        matches!(
            self,
            Self::Local {
                kind: LocalRun::ConfiguredCli | LocalRun::DefaultCli,
                ..
            }
        )
    }
}

/// The pinned comparison and the trusted policy a review reads.
pub struct Pinned {
    pub snap: LocalSnapshot,
    pub effective: EffectiveConfig,
    trusted: PolicyFiles,
    head: PolicyFiles,
    source: PolicySource,
}

impl Pinned {
    pub fn policy(&self) -> anyhow::Result<PolicySnapshot> {
        self.effective
            .policy_snapshot(self.source.clone(), Timestamp::now())
            .map_err(|err| Failure::no_result(format!("cannot hash policy: {err}")).into())
    }

    /// Whether the trusted policy names `review.block_on` rules, so a failed run fails its check.
    pub fn blocks(&self) -> bool {
        !self.effective.repository.config.review.block_on.is_empty()
    }
}

/// Commit messages a prompt names at most; the newest come first.
const MAX_INTENT_COMMITS: usize = 20;
/// Bytes of an `--intent-file` read at most; a prompt shows its first 8000 characters.
const MAX_INTENT_FILE_BYTES: u64 = 1 << 20;

/// `--intent-file`, else `args.intent` (such as a pull request's title and body), else the commit
/// messages of the change. History that cannot be read leaves no intent rather than failing the
/// review: intent is optional context.
fn read_requirements(
    args: &Request,
    redactor: &Redactor,
) -> anyhow::Result<Option<RequirementsDocument>> {
    let Some(path) = &args.requirements_file else {
        return Ok(None);
    };
    let max_bytes = u64::try_from(MAX_REQUIREMENTS_FILE_BYTES).unwrap_or(65_536);
    let bytes = fs::metadata(path)
        .and_then(|m| {
            if m.len() > max_bytes {
                Err(io::Error::other(format!("larger than {max_bytes} bytes")))
            } else {
                fs::read(path)
            }
        })
        .map_err(|e| Failure::invalid(format!("--requirements-file {}: {e}", path.display())))?;
    let raw = String::from_utf8_lossy(&bytes);
    let label = path
        .file_name()
        .and_then(|n| n.to_str())
        .map_or_else(|| path.display().to_string(), str::to_owned);
    let doc = parse_requirements_markdown(&label, &raw, redactor)
        .map_err(|e| Failure::invalid(format!("--requirements-file {}: {e}", path.display())))?;
    Ok(Some(doc))
}

fn intent(args: &Request, snap: &LocalSnapshot) -> anyhow::Result<Option<String>> {
    if let Some(path) = &args.intent_file {
        let read = fs::metadata(path)
            .and_then(|m| {
                if m.len() > MAX_INTENT_FILE_BYTES {
                    Err(io::Error::other("larger than 1 MiB"))
                } else {
                    fs::read(path)
                }
            })
            .map_err(|e| Failure::invalid(format!("--intent-file {}: {e}", path.display())))?;
        return Ok(Some(String::from_utf8_lossy(&read).into_owned()));
    }

    if let Some(description) = args
        .intent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(Some(description.to_owned()));
    }

    // A project review describes no change.
    if args.project.is_some() {
        return Ok(None);
    }

    let messages = snap.commit_messages(MAX_INTENT_COMMITS).ok();
    if args.head_kind == SnapshotHeadKind::Committed {
        return Ok(messages.map(|m| m.join("\n\n")));
    }

    let mut messages = messages.unwrap_or_default();
    messages.insert(
        0,
        "The uncommitted changes have no commit message of their own.".into(),
    );
    Ok(Some(messages.join("\n\n")))
}

/// Pins the comparison and reads the trusted policy at its target tip.
pub fn pin(args: &Request) -> anyhow::Result<Pinned> {
    let mut snap = match &args.project {
        Some(paths) => snapshot::capture_project(&args.comparison, args.head_kind, paths),
        None => snapshot::capture_with_kind(&args.comparison, args.head_kind),
    }
    .context("cannot pin the comparison")?;
    if let Some(repository) = &args.remote_repository {
        snap = snap
            .with_remote(
                repository.clone(),
                args.target_ref.clone(),
                args.head_ref.clone(),
            )
            .context("cannot bind remote snapshot")?;
    } else if args.target_ref.is_some() || args.head_ref.is_some() {
        snap = snap.with_refs(args.target_ref.clone(), args.head_ref.clone());
    }

    let (effective, trusted, head, source) = trusted_config(args, &snap)?;
    Ok(Pinned {
        snap,
        effective,
        trusted,
        head,
        source,
    })
}

/// Adds server-recorded waivers to their rules as exceptions; statuses stay as assessed.
fn waive(effective: &mut EffectiveConfig, waivers: &[(String, RuleException)]) {
    for (rule, exception) in waivers {
        if let Some(r) = effective
            .repository
            .rules
            .iter_mut()
            .find(|r| &r.id == rule)
        {
            r.exceptions.push(exception.clone());
        }
    }
}

/// What a review returns: its report, or with [`Gate::Estimate`] the estimate alone.
pub enum Reviewed {
    Report(Box<Report>),
    Estimate(Box<Estimate>),
}

/// What an evaluation review returns: the report plus raw pre-filter discoveries and candidates.
pub struct EvalOutcome {
    pub report: Report,
    pub candidates: Vec<Candidate>,
    pub searched: Vec<usize>,
    pub discovered: Vec<Discovered>,
    pub panel_size: usize,
    pub attempts: Vec<AttemptRecord>,
}

/// The output of a review that was asked to run.
fn ran(reviewed: Outcome) -> anyhow::Result<EvalOutcome> {
    match reviewed {
        Outcome::Ran(outcome) => Ok(*outcome),
        Outcome::Estimated(_) => anyhow::bail!("an estimate came back where a review was asked"),
    }
}

/// What [`execute`] returns.
enum Outcome {
    Ran(Box<EvalOutcome>),
    Estimated(Box<Estimate>),
}

/// Reviews and saves a new run in the local CLI store, or with [`Gate::Estimate`] stops before
/// the first model call and returns the estimate.
pub fn run_local_cli(mut args: Request, local_head: Option<LocalHead>) -> anyhow::Result<Reviewed> {
    let kind = if args.config.is_some() {
        LocalRun::ConfiguredCli
    } else {
        args.config = config::local_path(None)?;
        LocalRun::DefaultCli
    };
    if let Some(head) = &local_head {
        head.commit().hex().clone_into(&mut args.comparison.head);
    }

    let target = Target::local(&args, kind, local_head);
    Ok(match execute(&args, None, target)? {
        Outcome::Ran(outcome) => Reviewed::Report(Box::new(outcome.report)),
        Outcome::Estimated(estimate) => Reviewed::Estimate(estimate),
    })
}

/// Runs an evaluation, returning all candidates, pre-filter discoveries, and searched packets.
pub fn run_with_candidates(
    args: &Request,
    store: Option<StoreConfig>,
) -> anyhow::Result<EvalOutcome> {
    ran(execute(
        args,
        store,
        Target::local(args, LocalRun::Evaluation, None),
    )?)
}

/// Reviews into an existing server run under its lease.
pub fn run_claimed(
    args: &Request,
    store: StoreConfig,
    run: RunHandle,
    cancel: watch::Receiver<bool>,
) -> anyhow::Result<Report> {
    ran(execute(args, Some(store), Target::Claimed { run, cancel })?).map(|outcome| outcome.report)
}

#[tracing::instrument(name = "review", skip_all, fields(base = %args.comparison.base, head = %args.comparison.head))]
#[allow(clippy::too_many_lines)] // one review in order: pin, facts, plan, analysis, save
fn execute(args: &Request, store: Option<StoreConfig>, target: Target) -> anyhow::Result<Outcome> {
    let invalid_fake = |err: String| Failure::invalid(format!("invalid fake responses: {err}"));
    let fake = args
        .fake_responses
        .as_deref()
        .map(FakeResponses::read)
        .transpose()
        .map_err(invalid_fake)?;
    let Pinned {
        snap,
        mut effective,
        trusted,
        head,
        source,
    } = pin(args)?;
    waive(&mut effective, &args.waivers);
    let store = match (store, &target) {
        (Some(store), _) => store,
        (
            None,
            Target::Local {
                kind: LocalRun::DefaultCli,
                ..
            },
        ) => storage::local_store_config(args.config.as_deref(), &effective.server)
            .context("cannot locate the store")?,
        (None, _) => storage::store_config(args.config.as_deref(), &effective.server)
            .context("cannot locate the store")?,
    };
    if args.policy_ref.is_some() {
        tracing::warn!(source = ?source, "explicit policy revision instead of the target tip");
    }

    let now = Timestamp::now();
    // Project reviews defer syntax parsing to the selected files after selection and `--estimate`.
    let syntax = if args.project.is_some() {
        Vec::new()
    } else {
        syntax::collect(&snap, &effective.repository.effects)
    };
    let security_on = effective
        .repository
        .config
        .review
        .profiles
        .contains(&ReviewProfile::Security);
    let security_hits = args.project.is_none()
        && security_on
        && !scan(
            &snap.manifest,
            &snap,
            &effective.repository.config.review.fixture_paths,
            effective.repository.config.review.language,
        )
        .is_empty();
    let has_fake = fake.is_some();
    let mut routed = routing::plan_initial(args, &snap, &effective, &syntax, security_hits);
    if args.project.is_some() {
        routed.effective_budget = ModelLimits::new(&effective.server.budgets, Purpose::Project).run;
    }

    let mut model = model_profile(args, has_fake, &effective.server, routed.passes.deep_roles)?;
    let tenant_id = match &target {
        Target::Claimed { run, .. } => Some(run.partition.tenant_id.as_str()),
        Target::Local { .. } => None,
    };
    if routing::apply_budget_preflight(
        args,
        &effective,
        &store,
        tenant_id,
        model.as_ref(),
        now,
        &mut routed,
    ) {
        model = model_profile(args, has_fake, &effective.server, routed.passes.deep_roles)?;
        routing::check_single_call_budget(
            &effective,
            &store,
            tenant_id,
            model.as_ref(),
            now,
            &mut routed,
        );
    }

    let policy = effective
        .policy_snapshot(source, now)
        .map_err(|err| Failure::no_result(format!("cannot hash policy: {err}")))?;
    let script = match fake {
        Some(fake) => fake.script(&snap, now).map_err(invalid_fake)?,
        None => Scripted::default(),
    };
    let redactor = effective
        .server
        .redaction
        .redactor()
        .map_err(Failure::invalid)?;
    let cancel_flag = args
        .cancel_flag
        .clone()
        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
    if let Target::Claimed { cancel, .. } = &target
        && *cancel.borrow()
    {
        cancel_flag.store(true, Ordering::SeqCst);
    }

    let deep_before_facts = routed.passes.deep_roles;
    let need_project_scip = args.project.is_some() && model.is_some();
    let (
        mut facts,
        rule_check_facts,
        scip_map,
        mut derived,
        external,
        ci_gaps,
        kept_check_results,
        kept_check_findings,
        browser_artifacts,
    ) = derived_facts(
        args,
        &snap,
        &effective,
        syntax,
        &mut routed,
        FactOptions {
            allow_execution: !matches!(args.gate, Gate::Estimate),
            need_project_scip,
            redactor: &redactor,
            cancel_flag: &cancel_flag,
        },
        now,
    )
    .context("cannot collect facts")?;
    if deep_before_facts && !routed.passes.deep_roles {
        model = model_profile(args, has_fake, &effective.server, routed.passes.deep_roles)?;
    }

    tracing::info!(
        semantic = facts.semantic.len(),
        syntax = facts.syntax.len(),
        ci = facts.ci.len(),
        derived_evidence = derived.len(),
        external_evidence = external.len(),
        mode = routed.routing.as_ref().map(|r| r.selected_mode.as_str()),
        "facts collected"
    );
    let continued = match (args.continue_project, snap.snapshot.project.as_ref()) {
        (Some(continue_target), Some(scope)) => Some(project::resolve_continuation(
            &store,
            target.is_local_cli(),
            &snap.snapshot.repository,
            scope,
            continue_target,
        )?),
        _ => None,
    };
    let (plan, project_meta, selected_paths) = if args.project.is_some() && model.is_some() {
        let (plan, meta, paths) = project::select_project_plan(
            &snap,
            &effective,
            &facts,
            &scip_map,
            continued.as_ref(),
            args.project_max_units,
            now,
        );
        (plan, Some(meta), paths)
    } else {
        let mut plan = plan(
            &snap.snapshot.id,
            &snap.manifest,
            &effective.repository,
            &facts,
        );
        // Generic and repository rules are written for changes: a project review applies none.
        if args.project.is_some() {
            plan.obligations.clear();
            plan.preferences.clear();
            plan.scope.required_obligation_ids.clear();
        }

        (plan, None, BTreeSet::new())
    };

    let requirements = read_requirements(args, &redactor)?;
    let estimate_scope = if args.project.is_some() {
        EstimateScope::Project
    } else {
        EstimateScope::Change
    };
    if let Some(estimate) = estimate::check(
        args.gate,
        &plan,
        model.as_ref(),
        &routed.effective_budget,
        routed.routing.as_ref(),
        estimate_scope,
        project_meta.as_ref(),
        requirements.is_some(),
    )? {
        return Ok(Outcome::Estimated(Box::new(estimate)));
    }

    // Now that selection and `--estimate`/confirmation succeeded, collect syntax and LSP facts
    // only for the selected project files so depth-1 context populates their packets without
    // scanning unselected files.
    if args.project.is_some() && model.is_some() && !selected_paths.is_empty() {
        let project_syntax =
            syntax::collect_for_paths(&snap, &effective.repository.effects, &selected_paths);
        for fact in &project_syntax {
            let ev = fact
                .to_evidence(&snap.snapshot, now)
                .map_err(|err| Failure::no_result(format!("cannot hash syntax facts: {err}")))?;
            derived.push(ev);
        }
        facts.syntax = project_syntax;
        if routed.facts.semantic {
            let project_semantic = semantic::collect_facts_for_paths(
                &snap,
                &effective.server.tooling,
                &selected_paths,
            )
            .context("cannot collect semantic facts for selected project files")?;
            for fact in &project_semantic {
                let ev = fact.to_evidence(&snap.snapshot, now).map_err(|err| {
                    Failure::no_result(format!("cannot hash semantic facts: {err}"))
                })?;
                derived.push(ev);
            }
            facts.semantic = project_semantic;
        }
    }

    let mut deterministic = evaluate_rule_checks(&RuleChecksInput {
        snapshot: &snap.snapshot,
        manifest: &snap.manifest,
        plan: &plan,
        facts: &facts,
        check_facts: &rule_check_facts,
        reader: &snap,
        language: effective.repository.config.review.language,
        now,
    });
    derived.extend(mem::take(&mut deterministic.evidence));
    tracing::info!(
        units = plan.scope.units.len(),
        obligations = plan.obligations.len(),
        deterministic_assessments = deterministic.assessments.len(),
        deterministic_findings = deterministic.findings.len(),
        unreviewed = plan.unreviewed.len(),
        "plan fixed"
    );
    let resolved_intent = intent(args, &snap)?.map(|raw| {
        let stripped = strip_intent_controls(&raw);
        redactor.redact(&stripped).into_owned()
    });
    let target_meta = args.target.as_ref().map(|t| {
        let mut clean = t.clone();
        clean.intent = resolved_intent
            .as_deref()
            .and_then(clean_intent)
            .map(|s| sych_core::neutralize_prose(&redactor.redact(&s)));
        clean
    });
    let policy_review = PolicyReview {
        schema_version: SchemaVersion,
        provenance: effective.provenance,
        diff: policy_diff(&effective.repository, &trusted, &head, &effective.server),
    };
    let discovery_scope = if effective
        .repository
        .config
        .review
        .profiles
        .iter()
        .any(|p| *p != ReviewProfile::ProjectRules)
    {
        DiscoveryScope::AllUnits
    } else {
        DiscoveryScope::PromptRulesOnly
    };
    let routed_budgets = if args.project.is_some() {
        Budgets {
            project: routed.effective_budget,
            ..effective.server.budgets.clone()
        }
    } else {
        Budgets {
            analysis: routed.effective_budget,
            ..effective.server.budgets.clone()
        }
    };
    let parent = match (args.parent, &continued) {
        (Parent::Latest, Some(c)) => Parent::Run(c.run_id),
        (other, _) => other,
    };
    let prior_model_findings = continued.map(|c| c.prior_findings).unwrap_or_default();
    let related = if args.project.is_none() && routed.facts.architecture {
        RelatedContext::from_models(
            &snap.manifest,
            rule_check_facts
                .scip_projects
                .iter()
                .filter_map(|project| project.model.as_ref()),
            effective.repository.config.context.graph_depth_initial,
        )
    } else {
        RelatedContext::default()
    };
    drop(rule_check_facts);
    let session = Session {
        snap: &snap,
        related,
        policy: &policy,
        policy_review: &policy_review,
        plan: &plan,
        script,
        facts,
        derived,
        external,
        deterministic: &deterministic,
        limits: Limits::from_settings(&effective.repository.config.context),
        model: model.as_ref(),
        budgets: &routed_budgets,
        risk_audit: routed.passes.risk_audit,
        verify: args.verify,
        discovery_scope,
        expansion_rounds: routed.passes.expansion_rounds,
        intent: resolved_intent,
        target: target_meta,
        replay: args.replay.as_deref(),
        verification_stage_case: args.verification_stage_case.as_ref(),
        ci_gaps,
        expected_checks: &effective.repository.config.ci.expected_checks,
        routing: routed.routing,
        routing_gaps: &routed.gaps,
        parent,
        compare: args.compare,
        project_meta,
        prior_model_findings,
        language: effective.repository.config.review.language,
        fixture_paths: &effective.repository.config.review.fixture_paths,
        security: security_on,
        block_on: &effective.repository.config.review.block_on,
        rules: &effective.repository.rules,
        waivers: &args.waivers,
        schema_config: effective.repository.effective_schema_lint_config(),
        prior_revision: &args.prior_revision,
        invariants: &effective.repository.config.invariants,
        execution: args
            .execution
            .as_ref()
            .unwrap_or(&effective.server.execution),
        fork: HeadFork::from_bool(args.comparison.fork),
        isolated_runner: args.isolated_runner.clone(),
        cancel_flag,
        kept_check_results,
        kept_check_findings,
        browser_artifacts,
        requirements,
        redactor: &redactor,
        now,
    };
    let saved =
        storage::block_on(session.save(&store, target))?.map_err(|stopped| match stopped {
            Stopped::Invalid(err) => Failure::invalid(err),
            Stopped::Failed(err) => Failure::no_result(format!("{err}; no result was saved")),
            Stopped::Cancelled => Failure::Cancelled("cancelled; no result was saved".into()),
        })?;
    let report = Report {
        snapshot: Some(snap.snapshot),
        diff_manifest: Some(snap.manifest),
        policy,
        policy_review,
        external_input_manifest: saved.external,
        evidence_manifest: saved.evidence_manifest,
        evidence: saved.evidence,
        semantic_facts: saved.facts.semantic,
        syntax_facts: saved.facts.syntax,
        ci_facts: saved.facts.ci,
        ci_checks: saved.facts.ci_checks,
        effect_ledger: saved.facts.ledger,
        lint_facts: saved.facts.lint,
        architecture_facts: saved.facts.architecture,
        db_schema_facts: saved.facts.db_schema,
        error_contract_facts: saved.facts.error_contracts,
        deploy_context_facts: saved.facts.deploy_context,
        invariant_facts: saved.facts.invariants,
        runtime_comparisons: saved.facts.runtime_comparisons,
        runtime_decisions: saved.facts.runtime_decisions,
        context_packets: saved.packets,
        review_result: saved.result,
    };
    Ok(Outcome::Ran(Box::new(EvalOutcome {
        report,
        candidates: saved.candidates,
        searched: saved.searched,
        discovered: saved.discovered,
        panel_size: saved.panel_size,
        attempts: saved.attempts,
    })))
}
