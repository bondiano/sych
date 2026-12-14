//! The review pipeline: snapshot, trusted policy, facts, plan, context packets, model or fake
//! analysis, reduce and a durable result.

use std::process::ExitCode;
use std::{fs, io, mem};

use anyhow::Context;

use sych_adapters::git::{LocalHead, LocalSnapshot};
use sych_adapters::{error_contract, execution, rule_checks as adapter_checks, syntax};
use sych_core::analysis::intent::{clean_intent, strip_intent_controls};
use sych_core::broker::Limits;
use sych_core::config::{
    ArchitectureSettings, Budgets, EffectiveConfig, PolicyFiles, PolicyInput, ReviewProfile,
    RuleException, ServerConfig, ServerInput, policy_diff,
};
use sych_core::rule_checks::{RuleCheckFacts, RuleChecksInput, evaluate_rule_checks};
use sych_core::scan::scan;
use sych_core::{
    Candidate, CiFacts, Coverage, Evidence, FileChange, PolicySnapshot, PolicySource,
    Recommendation, ReviewResult, RunFacts, SchemaVersion, SnapshotHeadKind, SourceSide,
    SyntaxFacts, Timestamp, is_migration_path, plan, redact,
};
use sych_core::{deploy, effects};
use sych_storage::{RunHandle, StoreConfig};
use tokio::sync::watch;

use crate::analysis::DiscoveryScope;
use crate::args::{ExitPolicy, ModelSelection, Switch};
use crate::backend::{self, ResolveError, Routing};
use crate::errors::{EXIT_INCOMPLETE, EXIT_VIOLATION, Failure};
use crate::fake::{FakeResponses, Scripted};
use crate::render::{PolicyReview, Report};
use crate::{ci, config, semantic, snapshot, storage};

mod checkpoints;
mod db_schema;
mod estimate;
mod outcome;
mod project_history;
mod request;
mod routing;
mod schema;
mod session;
mod usage;

pub use estimate::{Estimate, Gate, LeftOut, one_call, text as estimate_text};
pub use request::{Parent, Request};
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

/// Facts, rule-check facts, derived and external evidence, and the CI task gaps of a run.
type Collected = (
    RunFacts,
    RuleCheckFacts,
    Vec<Evidence>,
    Vec<Evidence>,
    Vec<String>,
);

fn collect_execution_ci(
    args: &Request,
    snap: &LocalSnapshot,
    effective: &EffectiveConfig,
    routed: &mut routing::RoutedPlan,
    allow_execution: bool,
) -> (Vec<CiFacts>, Vec<String>) {
    let profiles = args
        .execution
        .as_ref()
        .unwrap_or(&effective.server.execution);
    let (executed, refused, attempted) = match (&routed.execution, allow_execution) {
        (routing::ExecutionPlan::Run(checks), true) if args.comparison.fork => {
            let refused = execution::refused_for_fork(profiles, checks);
            let attempted = refused.len();
            (Vec::new(), refused, attempted)
        }
        (routing::ExecutionPlan::Run(checks), true) => {
            let attempted = execution::selected_checks(profiles, checks).len();
            let (facts, gaps) = execution::run_profiles(snap, profiles, checks);
            (facts, gaps, attempted)
        }
        _ => (Vec::new(), Vec::new(), 0),
    };
    let succeeded = attempted.saturating_sub(refused.len());
    routing::apply_execution_outcome(args, effective, succeeded, &refused, routed);
    let ci_gaps = args
        .ci_gaps
        .iter()
        .cloned()
        .chain(refused.iter().map(ToString::to_string))
        .collect();
    (executed, ci_gaps)
}

/// Semantic (optional) and syntax facts of the snapshot with the evidence derived from them.
/// Imported CI reports come back as external evidence.
fn derived_facts(
    args: &Request,
    snap: &LocalSnapshot,
    effective: &EffectiveConfig,
    syntax: Vec<SyntaxFacts>,
    routed: &mut routing::RoutedPlan,
    allow_execution: bool,
    now: Timestamp,
) -> anyhow::Result<Collected> {
    let mut ci = ci::import(snap, &args.ci_facts, args.ci_manifest.as_deref())?;
    ci.extend(args.ci_imported.iter().cloned());
    // Off unless the server allows profiles and the routed depth requests execution;
    // a refused or failed check is a task gap (never launched during `--estimate`).
    let (executed, ci_gaps) = collect_execution_ci(args, snap, effective, routed, allow_execution);
    ci.extend(executed);
    let need_scip = adapter_checks::needs_scip(&effective.repository.rules);
    let facts = if routed.facts.semantic {
        semantic::collect_facts(snap, &effective.server.tooling)?
    } else {
        Vec::new()
    };
    let lint = match args.semantic {
        Switch::On => semantic::collect_lint(snap, &effective.server.tooling)?,
        Switch::Off => Vec::new(),
    };
    let (architecture, scip_projects) = if routed.facts.architecture {
        semantic::collect_architecture_with_scip(
            snap,
            &effective.server.tooling,
            &effective.repository.config.architecture,
            &effective.repository.config.review.fixture_paths,
            need_scip,
        )?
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
        )?
    } else {
        (Vec::new(), Vec::new())
    };
    let effects = &effective.repository.effects;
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
    let derived = facts
        .iter()
        .map(|f| f.to_evidence(&snap.snapshot, now))
        .chain(syntax.iter().map(|f| f.to_evidence(&snap.snapshot, now)))
        .chain(ledger.to_evidence(&snap.snapshot, now).transpose())
        .chain(lint.iter().map(|f| f.to_evidence(&snap.snapshot, now)))
        .chain(architecture.iter().map(|f| f.to_evidence(&snap.snapshot, now)))
        .chain(db_derived.into_iter().map(Ok))
        .chain(
            error_contracts
                .as_ref()
                .map(|ec| ec.to_evidence(&snap.snapshot, now)),
        )
        // The MIG obligations cite it; they exist only when a migration path changed.
        .chain(snap.manifest.files.iter().any(migration_changed).then(|| {
            deploy::matrix(effective.repository.deployment.as_ref())
                .to_evidence(&snap.snapshot, now)
        }))
        .collect::<Result<Vec<_>, _>>();
    let external = ci
        .iter()
        .map(|f| f.to_evidence(&snap.snapshot, now))
        .chain(db_external.into_iter().map(Ok))
        .collect::<Result<Vec<_>, _>>();
    let hashed = derived.and_then(|d| external.map(|e| (d, e)));
    let (derived, external) =
        hashed.map_err(|err| Failure::no_result(format!("cannot hash facts: {err}")))?;
    let facts = RunFacts {
        schema_version: SchemaVersion,
        semantic: facts,
        syntax,
        ci,
        ledger,
        lint,
        architecture,
        db_schema,
        error_contracts,
        schema_refs: schema::schema_refs(snap),
    };
    Ok((facts, rule_check_facts, derived, external, ci_gaps))
}

/// The routing of `--models`, resolved with its credentials; `None` for `fake`.
fn model_profile(
    args: &Request,
    fake_responses: bool,
    server: &ServerConfig,
    deep: bool,
) -> anyhow::Result<Option<Routing>> {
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

    let routing =
        backend::routing(config, server, selected, deep, args.run_mode).map_err(|e| match e {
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

/// The output of a review that was asked to run.
fn ran(reviewed: Outcome) -> anyhow::Result<(Report, Vec<Candidate>, Vec<usize>)> {
    match reviewed {
        Outcome::Ran(report, candidates, searched) => Ok((*report, candidates, searched)),
        Outcome::Estimated(_) => anyhow::bail!("an estimate came back where a review was asked"),
    }
}

/// What [`execute`] returns.
enum Outcome {
    Ran(Box<Report>, Vec<Candidate>, Vec<usize>),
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
        Outcome::Ran(report, ..) => Reviewed::Report(report),
        Outcome::Estimated(estimate) => Reviewed::Estimate(estimate),
    })
}

/// Runs an evaluation, returning all candidates and the packets a finished discovery searched.
pub fn run_with_candidates(
    args: &Request,
    store: Option<StoreConfig>,
) -> anyhow::Result<(Report, Vec<Candidate>, Vec<usize>)> {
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
    ran(execute(args, Some(store), Target::Claimed { run, cancel })?).map(|(report, ..)| report)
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
    let syntax = syntax::collect(&snap, &effective.repository.effects);
    let security_on = args.project.is_some()
        || effective
            .repository
            .config
            .review
            .profiles
            .contains(&ReviewProfile::Security);
    let security_hits = security_on
        && !scan(
            &snap.manifest,
            &snap,
            &effective.repository.config.review.fixture_paths,
            effective.repository.config.review.language,
        )
        .is_empty();
    let has_fake = fake.is_some();
    let mut routed = routing::plan_initial(args, &snap, &effective, &syntax, security_hits);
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
    let deep_before_facts = routed.passes.deep_roles;
    let (facts, rule_check_facts, mut derived, external, ci_gaps) = derived_facts(
        args,
        &snap,
        &effective,
        syntax,
        &mut routed,
        !matches!(args.gate, Gate::Estimate),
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

    if let Some(estimate) = estimate::check(
        args.gate,
        &plan,
        model.as_ref(),
        &routed.effective_budget,
        routed.routing.as_ref(),
    )? {
        return Ok(Outcome::Estimated(Box::new(estimate)));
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
    let redactor = effective
        .server
        .redaction
        .redactor()
        .map_err(Failure::invalid)?;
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
    let routed_budgets = Budgets {
        analysis: routed.effective_budget,
        ..effective.server.budgets.clone()
    };
    let session = Session {
        snap: &snap,
        policy: &policy,
        policy_review: &policy_review,
        plan: &plan,
        script,
        facts: &facts,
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
        ci_gaps: &ci_gaps,
        routing: routed.routing,
        routing_gaps: &routed.gaps,
        parent: args.parent,
        compare: args.compare,
        language: effective.repository.config.review.language,
        fixture_paths: &effective.repository.config.review.fixture_paths,
        security: security_on,
        block_on: &effective.repository.config.review.block_on,
        rules: &effective.repository.rules,
        waivers: &args.waivers,
        schema_config: effective.repository.effective_schema_lint_config(),
        prior_revision: &args.prior_revision,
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
        semantic_facts: facts.semantic,
        syntax_facts: facts.syntax,
        ci_facts: facts.ci,
        effect_ledger: facts.ledger,
        lint_facts: facts.lint,
        architecture_facts: facts.architecture,
        db_schema_facts: facts.db_schema,
        error_contract_facts: facts.error_contracts,
        context_packets: saved.packets,
        review_result: saved.result,
    };
    Ok(Outcome::Ran(
        Box::new(report),
        saved.candidates,
        saved.searched,
    ))
}
