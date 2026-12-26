//! Shared fixtures, scripted provider harness, and builders for `invariants_pass` e2e tests.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Instant;

use serde::Deserialize;
use serde_json::{Value, json};
use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::invariants::{CollectInput, collect};
use sych_adapters::syntax;
use sych_app::analysis::{DiscoveryScope, Engine, HeadFork, Outcome, ReviewScope};
use sych_core::analysis::{PriorRevisionContext, packet_evidence};
use sych_core::broker::{
    BrokerInput, EvidencePacket, Limits as BrokerLimits, SeedMode, build_packets,
};
use sych_core::config::{AggregationMode, Budgets, Execution, RepositoryPolicy, ServerConfig};
use sych_core::effects::EffectLedger;
use sych_core::invariants::InvariantSettings;
use sych_core::model::{ModelProvider, ModelReply, ModelRequest, ProviderError, Speaker};
use sych_core::{
    CiFacts, CiFormat, CiManifest, CiTest, Evidence, PolicySnapshotId, ReviewLanguage, ReviewPlan,
    RunFacts, RunId, SchemaVersion, SourceSide, TestStatus, Timestamp, plan, sha256,
};
use sych_storage::{Partition, Storage, TENANT_LOCAL};
use tempfile::TempDir;
use tokio::task::yield_now;

use super::harness::{Recorder, database, git, reply, router};

struct OkProvider {
    answer: fn(&ModelRequest) -> ModelReply,
    calls: RefCell<Vec<String>>,
}

impl ModelProvider for OkProvider {
    async fn complete(&self, request: &ModelRequest) -> Result<ModelReply, ProviderError> {
        self.calls.borrow_mut().push(request.schema_name.clone());
        yield_now().await;
        Ok((self.answer)(request))
    }
}

#[derive(Deserialize)]
pub struct EvalCaseFixture {
    pub id: String,
    pub base: BTreeMap<String, String>,
    pub head: BTreeMap<String, String>,
}

pub fn write_file(root: &Path, rel: &str, body: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }

    fs::write(full, body).expect("write");
}

pub fn repo_of(base: &[(&str, &str)], head: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let d = dir.path();
    git(d, &["init", "-q", "-b", "main"]);
    for (rel, body) in base {
        write_file(d, rel, body);
    }
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "base"]);
    for (rel, body) in head {
        write_file(d, rel, body);
    }
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "head"]);
    dir
}

pub fn materialize_eval_case(path: &Path) -> (String, TempDir) {
    let raw = fs::read_to_string(path).expect("read fixture");
    let case: EvalCaseFixture = serde_saphyr::from_str(&raw).expect("parse fixture");
    let base: Vec<(&str, &str)> = case
        .base
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let head: Vec<(&str, &str)> = case
        .head
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    (case.id, repo_of(&base, &head))
}

/// Finds a `ref-N` and its start line whose header contains `needle`.
pub fn find_ref(request: &ModelRequest, side: &str, needle: &str) -> (String, u32) {
    let user = &request
        .messages
        .iter()
        .find(|m| m.speaker == Speaker::User)
        .expect("user message")
        .content;
    user.lines()
        .filter_map(|l| l.strip_prefix("<<<DATA "))
        .find_map(|l| {
            let mut words = l.split(' ').skip(1);
            let (id, s, place) = (words.next()?, words.next()?, words.next()?);
            let start = place.rsplit_once(':')?.1.split('-').next()?.parse().ok()?;
            (id.starts_with("ref-") && s == side && l.contains(needle))
                .then(|| (id.to_owned(), start))
        })
        .unwrap_or_else(|| panic!("missing ref ({side}, {needle}) in:\n{user}"))
}

/// Finds the `ev-N` id whose description line in `# Evidence ids` contains `needle`.
pub fn find_ev(request: &ModelRequest, needle: &str) -> Option<String> {
    let user = &request
        .messages
        .iter()
        .find(|m| m.speaker == Speaker::User)?
        .content;
    user.lines().find_map(|l| {
        let rest = l.strip_prefix("- ")?;
        let (id, desc) = rest.split_once(": ")?;
        (id.starts_with("ev-") && desc.contains(needle)).then(|| id.to_owned())
    })
}

#[derive(Default)]
pub struct RunOptions {
    pub settings: InvariantSettings,
    pub execution: Execution,
    pub fork: bool,
    pub include_isolated_ci_failure: bool,
    pub now_override: Option<fn() -> Timestamp>,
}

pub struct PassRun {
    pub outcome: Outcome,
    pub calls: Vec<String>,
    pub facts: RunFacts,
    pub collect_us: u128,
}

struct PreparedRun {
    snap: LocalSnapshot,
    policy: RepositoryPolicy,
    facts: RunFacts,
    extra_ev: Vec<Evidence>,
    collect_us: u128,
}

fn prepare_run(repo: &Path, opts: &RunOptions) -> PreparedRun {
    let snap = LocalSnapshot::capture(&SnapshotRequest {
        repo,
        base: "HEAD~1",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snapshot");
    let server = ServerConfig::engine_default();
    let files = snap.policy_files(SourceSide::TargetTip).expect("policy");
    let mut policy = RepositoryPolicy::parse(&files, &server).expect("policy");
    policy.config.invariants = opts.settings.clone();

    let syn = syntax::collect(&snap, &policy.effects);
    let ledger = EffectLedger::default();
    let mut ci = Vec::new();
    let mut extra_ev: Vec<Evidence> = Vec::new();
    if opts.include_isolated_ci_failure {
        let isolated = isolated_failing_ci(&snap);
        let ev = isolated
            .to_evidence(&snap.snapshot, Timestamp::now())
            .expect("ev");
        extra_ev.push(ev);
        ci.push(isolated);
    }

    let started = Instant::now();
    let inv_facts = collect(&CollectInput {
        snapshot: &snap,
        settings: &opts.settings,
        syntax: &syn,
        semantic: &[],
        ledger: &ledger,
        ci: &ci,
        ci_checks: &[],
        fixture_paths: &policy.config.review.fixture_paths,
    })
    .map(Box::new);
    let collect_us = started.elapsed().as_micros();

    if let Some(inv) = &inv_facts {
        extra_ev.push(
            inv.to_evidence(&snap.snapshot, Timestamp::now())
                .expect("ev"),
        );
    }

    let facts = RunFacts {
        syntax: syn,
        ci,
        ledger,
        invariants: inv_facts,
        ..RunFacts::default()
    };
    PreparedRun {
        snap,
        policy,
        facts,
        extra_ev,
        collect_us,
    }
}

fn build_run_packets(
    run_id: RunId,
    policy_id: &PolicySnapshotId,
    review_plan: &ReviewPlan,
    prepared: &PreparedRun,
) -> (Vec<EvidencePacket>, Vec<Evidence>, Vec<Evidence>) {
    let packets = build_packets(
        &BrokerInput {
            run_id,
            snapshot_id: &prepared.snap.snapshot.id,
            policy_snapshot_id: policy_id,
            access_scope: &prepared.snap.snapshot.repository,
            plan: review_plan,
            manifest: &prepared.snap.manifest,
            facts: &[],
            syntax: &prepared.facts.syntax,
            ci: &prepared.facts.ci,
            head_compiled: false,
            ledger: &prepared.facts.ledger,
            lint: &[],
            architecture: &[],
            db_schema: &[],
            error_contracts: None,
            deploy_context: None,
            invariants: prepared.facts.invariants.as_deref(),
            limits: BrokerLimits::from_settings(&prepared.policy.config.context),
            seed_mode: SeedMode::DiffHunks,
        },
        &prepared.snap,
    );
    let pkt_ev: Vec<Evidence> = packets
        .iter()
        .map(|p| packet_evidence(p, &prepared.snap.snapshot, Timestamp::now()).expect("hash"))
        .collect();
    let mut all_ev = pkt_ev.clone();
    all_ev.extend(prepared.extra_ev.iter().cloned());
    (packets, pkt_ev, all_ev)
}

pub async fn run_invariants_engine(
    repo: &Path,
    answer: fn(&ModelRequest) -> ModelReply,
    opts: RunOptions,
) -> PassRun {
    let prepared = prepare_run(repo, &opts);
    let review_plan = plan(
        &prepared.snap.snapshot.id,
        &prepared.snap.manifest,
        &prepared.policy,
        &prepared.facts,
    );
    let store_dir = database::TestDir::new().await;
    let store = store_dir.config();
    Storage::migrate(store).await.expect("migrate");
    let storage = Storage::open(store).await.expect("open");
    let policy_id = PolicySnapshotId(sha256(b"policy"));
    let handle = storage
        .begin_run(
            &Partition {
                tenant_id: TENANT_LOCAL.into(),
                access_scope: prepared.snap.snapshot.repository.clone(),
            },
            "invariants-pass-e2e",
            &prepared.snap.snapshot.id,
            &policy_id,
            Timestamp::now(),
        )
        .await
        .expect("run");

    let (packets, pkt_ev, all_ev) =
        build_run_packets(handle.id, &policy_id, &review_plan, &prepared);
    let provider = OkProvider {
        answer,
        calls: RefCell::new(Vec::new()),
    };
    let ledger_rec = Recorder {
        storage: &storage,
        kept: RefCell::default(),
    };
    let mut r = router(&provider, &ledger_rec, handle.id, &Budgets::default());
    if let Some(now_fn) = opts.now_override {
        r.now = now_fn;
    }

    let engine = Engine {
        router: r,
        snap: &prepared.snap,
        plan: &review_plan,
        packets: &packets,
        packet_evidence: &pkt_ev,
        facts: &prepared.facts,
        evidence: &all_ev,
        known: Vec::new(),
        batch_tokens: 48_000,
        batch_units: usize::MAX,
        risk_audit: false,
        verify: true,
        discovery_scope: DiscoveryScope::AllUnits,
        review_scope: ReviewScope::Change,
        expansion_rounds: 0,
        aggregation_mode: AggregationMode::Evidence,
        min_votes: None,
        panel_expansion_rounds: 0,
        intent: None,
        parallel: 1,
        language: ReviewLanguage::En,
        fixture_paths: &[],
        security: false,
        prior_revision: &PriorRevisionContext::default(),
        invariants: opts.settings,
        execution: &opts.execution,
        fork: HeadFork::from_bool(opts.fork),
        isolated_runner: None,
        cancel_flag: None,
        requirements: None,
        redactor: sych_core::Redactor::builtin(),
    };
    let outcome = engine.run().await;
    drop(engine);
    PassRun {
        outcome,
        calls: provider.calls.into_inner(),
        facts: prepared.facts,
        collect_us: prepared.collect_us,
    }
}

pub fn empty_discovery() -> ModelReply {
    reply(
        &json!({"candidates": [], "context_requests": [], "unresolved_questions": []}).to_string(),
    )
}

pub fn invariant_draft_json(
    domain: &str,
    statement: &str,
    mismatch: &str,
    src_ref: (&str, u32),
    chg_ref: (&str, u32),
    focused: Option<&Value>,
) -> Value {
    json!({
        "domain": domain,
        "invariant_statement": statement,
        "invariant_source_anchors": [{"ref_id": src_ref.0, "start_line": src_ref.1, "end_line": src_ref.1}],
        "affected_change_anchors": [{"ref_id": chg_ref.0, "start_line": chg_ref.1, "end_line": chg_ref.1}],
        "observable_mismatch": mismatch,
        "conditions": ["triggered on changed path"],
        "causal_chain": ["change omits guard", "invariant breaks"],
        "consequences": [mismatch],
        "proposed_severity": "HIGH",
        "refutation": "is the invariant enforced elsewhere?",
        "evidence_ids": [],
        "existing_test_refs": ["tests/invariant_test.rs"],
        "focused_test": focused
    })
}

fn isolated_failing_ci(snap: &LocalSnapshot) -> CiFacts {
    CiFacts {
        schema_version: SchemaVersion,
        source_snapshot_id: snap.snapshot.id.clone(),
        format: CiFormat::SychManifest,
        report: "focused.out".into(),
        manifest: Some(CiManifest {
            schema_version: SchemaVersion,
            job: "execution:invariant-focused".into(),
            tested_oid: snap.snapshot.head.hex().to_owned(),
            toolchain: "alpine@sha256:00".into(),
            target: "docker".into(),
            features: Vec::new(),
            command: Some("/usr/local/bin/check".into()),
            config_sha256: None,
            environment: Some("isolated-docker".into()),
            job_url: None,
            target_tip_oid: None,
        }),
        diagnostics: Vec::new(),
        tests: vec![CiTest {
            name: "retry_does_not_double_charge".into(),
            suite: "assertion".into(),
            file: None,
            status: TestStatus::Failed,
            message: Some("expected 1 charge, observed 2".into()),
        }],
        build_success: Some(true),
        limitations: vec![
            "BASE_DIFFERS: assertion/retry_does_not_double_charge is Passed on the diff base \
             and Failed on the head"
                .into(),
        ],
        coverage: Vec::new(),
        origin: None,
        terraform: None,
        runner: Some("invariant-focused in alpine".into()),
        kubernetes: None,
        db_schema_snapshot: None,
        db_model_manifest: None,
        side: None,
        runtime_observations: None,
    }
}
