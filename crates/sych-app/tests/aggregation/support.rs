//! Shared repository, scripted panel provider, ledger, and JSON builders for aggregation tests.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::future::{Future, ready};
use std::sync::Mutex;

use serde_json::{Value, json};
use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::openrouter::CAPABILITIES;
use sych_adapters::syntax;
use sych_app::analysis::{DiscoveryScope, Engine, HeadFork, Outcome, ReviewScope};
use sych_core::analysis::{PriorRevisionContext, packet_evidence};
use sych_core::broker::{BrokerInput, Limits as BrokerLimits, SeedMode, build_packets};
use sych_core::config::{
    AggregationMode, BillingKind, Budgets, Enforcement, Execution, RepositoryPolicy, Role,
    ServerConfig,
};
use sych_core::effects::EffectLedger;
use sych_core::invariants::InvariantSettings;
use sych_core::model::{
    Checkpoint, Denied, Hop, Ledger, LedgerError, Limits, ModelProvider, ModelReply, ModelRequest,
    PriceCard, ProviderError, Purpose, REVIEW_ROLES, Reservation, Route, RoutePlan, Router,
    Settlement,
};
use sych_core::{
    AttemptId, MicroUsd, PolicySnapshotId, Redactor, RunFacts, RunId, SourceSide, Timestamp, plan,
    sha256,
};
use sych_storage::TENANT_LOCAL;
use tempfile::TempDir;
use tokio::runtime::Builder;

use super::harness::{first_ref, git, reply};

type ReplyHandler = Box<dyn Fn(&ModelRequest) -> Result<ModelReply, ProviderError> + Send + Sync>;

pub struct TestLedger {
    kept: RefCell<Vec<Checkpoint>>,
}

impl Ledger for TestLedger {
    fn reserve(
        &self,
        _reservation: &Reservation,
        _limits: &Limits,
    ) -> impl Future<Output = Result<Result<(), Denied>, LedgerError>> {
        ready(Ok(Ok(())))
    }

    fn settle(
        &self,
        _attempt: AttemptId,
        _settlement: &Settlement,
        _at: Timestamp,
    ) -> impl Future<Output = Result<(), LedgerError>> {
        ready(Ok(()))
    }

    fn checkpoint(&self, checkpoint: &Checkpoint) -> impl Future<Output = Result<(), LedgerError>> {
        self.kept.borrow_mut().push(checkpoint.clone());
        ready(Ok(()))
    }
}

pub struct PanelProvider {
    handler: ReplyHandler,
    requests: Mutex<Vec<ModelRequest>>,
}

impl PanelProvider {
    pub fn new(
        handler: impl Fn(&ModelRequest) -> Result<ModelReply, ProviderError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            handler: Box::new(handler),
            requests: Mutex::new(Vec::new()),
        }
    }

    pub fn recorded(&self) -> Vec<ModelRequest> {
        self.requests.lock().expect("lock").clone()
    }
}

impl ModelProvider for PanelProvider {
    fn complete(
        &self,
        request: &ModelRequest,
    ) -> impl Future<Output = Result<ModelReply, ProviderError>> {
        self.requests.lock().expect("lock").push(request.clone());
        ready((self.handler)(request))
    }
}

pub fn custom_repo(base_files: &[(&str, &str)], head_files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let d = dir.path();
    git(d, &["init", "-q", "-b", "main"]);
    for (path, text) in base_files {
        let full = d.join(path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("parent dir");
        }

        fs::write(full, text).expect("write base");
    }
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "base"]);
    for (path, text) in head_files {
        let full = d.join(path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("parent dir");
        }

        fs::write(full, text).expect("write head");
    }
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "head"]);
    dir
}

pub fn reply_from(model: &str, text: &str) -> ModelReply {
    ModelReply {
        resolved_model: Some(model.to_owned()),
        ..reply(text)
    }
}

fn scripted_hop<'a>(
    provider: &'a PanelProvider,
    profile: &str,
    model: &str,
) -> Hop<'a, PanelProvider> {
    Hop {
        provider,
        route: Route {
            profile: profile.to_owned(),
            provider: "fixture".into(),
            adapter: "scripted".into(),
            model: model.to_owned(),
            billing: BillingKind::ApiUsage,
            enforcement: Enforcement::ApiHard,
            capabilities: CAPABILITIES,
        },
        price: Some(PriceCard {
            input_per_mtok: 300_000,
            output_per_mtok: 1_200_000,
        }),
        fixed_fee: None,
    }
}

fn build_router<'a>(
    panel_profiles: &[(&str, &str)],
    provider: &'a PanelProvider,
    ledger: &'a TestLedger,
    run_id: RunId,
    budgets: &Budgets,
) -> Router<'a, PanelProvider, TestLedger> {
    let mut hops = BTreeMap::new();
    let mut reviewer_panel = Vec::new();
    for &(profile, model) in panel_profiles {
        reviewer_panel.push(vec![profile.to_owned()]);
        hops.entry(profile.to_owned())
            .or_insert_with(|| Ok(scripted_hop(provider, profile, model)));
    }
    hops.entry("verifier".to_owned())
        .or_insert_with(|| Ok(scripted_hop(provider, "verifier", "fixture/verifier")));
    let primary = panel_profiles[0].0.to_owned();
    let chains = REVIEW_ROLES
        .iter()
        .map(|&role| {
            let chosen = if role == Role::Verifier {
                "verifier".to_owned()
            } else {
                primary.clone()
            };
            (role, vec![chosen])
        })
        .collect();
    Router {
        hops,
        plan: RoutePlan {
            chains,
            reviewer_panel,
            revision: "panel-fixture".into(),
        },
        on: Vec::new(),
        cooldown_seconds: 0,
        ledger,
        tenant_id: TENANT_LOCAL.into(),
        run_id,
        purpose: Purpose::Analysis,
        limits: Limits::new(budgets, Purpose::Analysis),
        deadline: None,
        now: Timestamp::now,
        redactor: Redactor::builtin(),
        cooldowns: RefCell::default(),
        exhausted: RefCell::default(),
        reuse: BTreeMap::new(),
        models_revision: "panel-fixture".into(),
        eligible: None,
    }
}

pub fn panel_run(
    dir: &TempDir,
    panel_profiles: &[(&str, &str)],
    mode: AggregationMode,
    min_votes: Option<u32>,
    provider: &PanelProvider,
) -> (Outcome, Vec<Checkpoint>) {
    let snap = LocalSnapshot::capture(&SnapshotRequest {
        repo: dir.path(),
        base: "HEAD~1",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snapshot");
    let server = ServerConfig::engine_default();
    let policy_files = snap.policy_files(SourceSide::TargetTip).expect("policy");
    let policy = RepositoryPolicy::parse(&policy_files, &server).expect("policy");
    let facts = RunFacts {
        syntax: syntax::collect(&snap, &policy.effects),
        ledger: EffectLedger::default(),
        ..RunFacts::default()
    };
    let policy_id = PolicySnapshotId(sha256(b"panel-policy"));
    let review_plan = plan(&snap.snapshot.id, &snap.manifest, &policy, &facts);
    let run_id = RunId::new_v7();
    let packets = build_packets(
        &BrokerInput {
            run_id,
            snapshot_id: &snap.snapshot.id,
            policy_snapshot_id: &policy_id,
            access_scope: &snap.snapshot.repository,
            plan: &review_plan,
            manifest: &snap.manifest,
            facts: &facts.semantic,
            syntax: &facts.syntax,
            ci: &facts.ci,
            head_compiled: false,
            ledger: &facts.ledger,
            lint: &facts.lint,
            architecture: &facts.architecture,
            db_schema: &facts.db_schema,
            error_contracts: None,
            deploy_context: None,
            invariants: None,
            limits: BrokerLimits::from_settings(&policy.config.context),
            seed_mode: SeedMode::DiffHunks,
        },
        &snap,
    );
    let packet_evidence: Vec<_> = packets
        .iter()
        .map(|p| packet_evidence(p, &snap.snapshot, Timestamp::UNIX_EPOCH).expect("ev"))
        .collect();
    let mut budgets = Budgets::default();
    budgets.analysis.max_attempts = Some(30);
    budgets.analysis.max_cost_micro_usd = Some(MicroUsd(5_000_000));
    budgets.analysis.max_parallel_calls = Some(4);

    let ledger = TestLedger {
        kept: RefCell::default(),
    };
    let execution = Execution::default();
    let engine = Engine {
        router: build_router(panel_profiles, provider, &ledger, run_id, &budgets),
        snap: &snap,
        plan: &review_plan,
        packets: &packets,
        packet_evidence: &packet_evidence,
        facts: &facts,
        evidence: &packet_evidence,
        known: Vec::new(),
        batch_tokens: 48_000,
        batch_units: usize::MAX,
        risk_audit: false,
        verify: true,
        discovery_scope: DiscoveryScope::AllUnits,
        review_scope: ReviewScope::Change,
        expansion_rounds: 0,
        aggregation_mode: mode,
        min_votes,
        panel_expansion_rounds: 0,
        intent: None,
        parallel: 4,
        language: policy.config.review.language,
        fixture_paths: &[],
        security: false,
        prior_revision: &PriorRevisionContext::default(),
        invariants: InvariantSettings::default(),
        execution: &execution,
        fork: HeadFork::SameRepo,
        isolated_runner: None,
        cancel_flag: None,
        requirements: None,
        redactor: sych_core::Redactor::builtin(),
    };
    let rt = Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("runtime");
    let outcome = rt.block_on(engine.run());
    drop(engine);
    (outcome, ledger.kept.into_inner())
}

pub fn defect_candidate(ref_id: &str, line: u32, claim: &str) -> Value {
    json!({
        "category": "DEFECT",
        "claim": claim,
        "conditions": ["reachable input"],
        "causal_chain": ["step 1"],
        "consequence": "runtime defect",
        "anchors": [{"ref_id": ref_id, "start_line": line, "end_line": line}],
        "evidence_ids": [],
        "obligation_ids": [],
        "proposed_severity": "MEDIUM",
        "disproof_question": "is a caller guarding this?"
    })
}

pub fn verdict_json(
    cand_id: &str,
    verdict: &str,
    ref_id: &str,
    line: u32,
    title: &str,
    same_defect_as: Option<&str>,
) -> Value {
    json!({
        "candidate_id": cand_id,
        "verdict": verdict,
        "category": "DEFECT",
        "severity": "MEDIUM",
        "support": "SEMANTIC_ARGUMENT",
        "title": title,
        "explanation": format!("Verified {title}."),
        "anchors": [{"ref_id": ref_id, "start_line": line, "end_line": line}],
        "evidence_ids": [],
        "alternatives_checked": ["caller guard"],
        "suggested_action": "Add explicit check.",
        "validation_expectation": "Add unit test.",
        "limitations": [],
        "suggested_change": null,
        "unverified_external_assumptions": [],
        "same_defect_as": same_defect_as,
    })
}

pub fn singleton_discovery_reply(req: &ModelRequest) -> ModelReply {
    if req.model == "vendor-a/model-a" {
        let (id, line) = first_ref(req, "HEAD");
        reply_from(
            &req.model,
            &json!({
                "candidates": [defect_candidate(&id, line + 1, "timeout_ms == 0 retries forever")],
                "context_requests": [],
                "unresolved_questions": []
            })
            .to_string(),
        )
    } else {
        reply_from(
            &req.model,
            &json!({"candidates": [], "context_requests": [], "unresolved_questions": []})
                .to_string(),
        )
    }
}

pub fn caller_guard_repo() -> TempDir {
    let caller_go = r#"package artifacts

import (
	"errors"
	"path/filepath"
)

func ServeArtifact(baseDir, rel string) ([]byte, error) {
	if rel == "" || !filepath.IsLocal(rel) {
		return nil, errors.New("invalid artifact path")
	}
	return readArtifact(baseDir, rel)
}
"#;
    let reader_base = "package artifacts\n\nimport (\n\t\"os\"\n\t\"path/filepath\"\n)\n\nfunc readArtifact(baseDir, rel string) ([]byte, error) {\n\tfull := filepath.Join(baseDir, rel)\n\treturn os.ReadFile(full)\n}\n";
    let reader_head = "package artifacts\n\nimport (\n\t\"os\"\n\t\"path/filepath\"\n)\n\nfunc readArtifact(baseDir, rel string) ([]byte, error) {\n\treturn os.ReadFile(filepath.Join(baseDir, rel))\n}\n";
    custom_repo(
        &[("caller.go", caller_go), ("reader.go", reader_base)],
        &[("reader.go", reader_head)],
    )
}
