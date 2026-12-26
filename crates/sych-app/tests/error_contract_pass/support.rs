//! Shared repository, CI/lint fixture and Engine runner helpers for `error_contract_pass` tests.

use std::cell::RefCell;
use std::fs;

use serde_json::{Value, json};
use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::{error_contract, syntax};
use sych_app::analysis::{DiscoveryScope, Engine, HeadFork, Outcome, ReviewScope};
use sych_app::render::{PolicyReview, Report};
use sych_core::analysis::{PriorRevisionContext, packet_evidence};
use sych_core::broker::{
    BrokerInput, EvidencePacket, Limits as BrokerLimits, SeedMode, build_packets,
};
use sych_core::config::{
    AggregationMode, Budgets, EffectiveConfig, Execution, PolicyDiff, PolicyInput, ServerInput,
};
use sych_core::effects::EffectLedger;
use sych_core::invariants::InvariantSettings;
use sych_core::model::{ModelReply, ModelRequest, ProviderError, Speaker};
use sych_core::{
    BackendStatus, CiFacts, CiFormat, CiManifest, CiTest, DEFAULT_ATTENTION_THRESHOLD, Evidence,
    EvidenceManifest, ExecutionOutcome, ExternalInputManifest, LintFacts, PolicySnapshot,
    PolicySnapshotId, PolicySource, Producer, Provenance, ReduceInput, ResultId, ReviewLanguage,
    ReviewPlan, ReviewResult, RunFacts, RunId, RunInfo, SchemaVersion, SourceSide, TestStatus,
    Timestamp, UsageSummary, finalize, plan, reduce,
};
use sych_storage::{Partition, Storage, TENANT_LOCAL};
use tempfile::TempDir;

use super::harness::{self, first_ref, git};

thread_local! {
    pub static SEEN_PROMPTS: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
}

pub fn build_repo(base: &[(&str, &str)], head: &[(&str, &str)]) -> (TempDir, LocalSnapshot) {
    let dir = TempDir::new().expect("tempdir");
    let d = dir.path();
    git(d, &["init", "-q", "-b", "main"]);
    for (path, body) in base {
        let full = d.join(path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }

        fs::write(&full, body).expect("write base");
    }
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "base"]);
    git(d, &["branch", "target"]);
    for (path, body) in head {
        let full = d.join(path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }

        fs::write(&full, body).expect("write head");
    }
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "head"]);
    let snap = LocalSnapshot::capture(&SnapshotRequest {
        repo: d,
        base: "target",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1_000_000,
    })
    .expect("capture");
    (dir, snap)
}

pub fn green_ci_and_lint(snap: &LocalSnapshot, file: &str) -> (Vec<LintFacts>, Vec<CiFacts>) {
    let lint = vec![LintFacts {
        schema_version: SchemaVersion,
        source_snapshot_id: snap.snapshot.id.clone(),
        side: SourceSide::Head,
        producer: Producer {
            name: "ruff".into(),
            version: "0.17.2".into(),
            config_hash: None,
        },
        status: BackendStatus::Ready,
        files: vec![file.into()],
        config: Vec::new(),
        diagnostics: Vec::new(),
        introduced: Vec::new(),
        limitations: Vec::new(),
    }];
    let mut ci = CiFacts::new(
        snap.snapshot.id.clone(),
        CiFormat::Junit,
        "junit.xml".into(),
    );
    ci.manifest = Some(CiManifest {
        schema_version: SchemaVersion,
        job: "github:ci/tests".into(),
        tested_oid: snap.snapshot.head.hex().to_owned(),
        toolchain: "python 3.13".into(),
        target: "linux-x86_64".into(),
        features: Vec::new(),
        command: None,
        config_sha256: None,
        environment: None,
        job_url: None,
        target_tip_oid: None,
    });
    ci.tests = vec![CiTest {
        name: "test_happy_path".into(),
        suite: "unit".into(),
        file: Some("tests/test_parse.py".into()),
        status: TestStatus::Passed,
        message: None,
    }];
    (lint, vec![ci])
}

pub async fn run_engine(
    snap: &LocalSnapshot,
    lint: Vec<LintFacts>,
    ci: Vec<CiFacts>,
    answer: fn(&ModelRequest) -> Result<ModelReply, ProviderError>,
) -> (Outcome, Vec<String>, ReviewResult, Report) {
    let now = Timestamp::now();
    let (effective, policy_snap, facts, derived, external) = prepare_inputs(snap, lint, ci, now);
    let planned = plan(
        &snap.snapshot.id,
        &snap.manifest,
        &effective.repository,
        &facts,
    );
    let store_dir = harness::database::TestDir::new().await;
    let store = store_dir.config();
    Storage::migrate(store).await.expect("migrate");
    let storage = Storage::open(store).await.expect("open");
    let handle = storage
        .begin_run(
            &Partition {
                tenant_id: TENANT_LOCAL.into(),
                access_scope: snap.snapshot.repository.clone(),
            },
            "fixture",
            &snap.snapshot.id,
            &policy_snap.id,
            now,
        )
        .await
        .expect("begin run");
    let run_id = handle.id;
    let packets = build_run_packets(snap, run_id, &policy_snap.id, &planned, &facts, &effective);
    let pkt_ev: Vec<Evidence> = packets
        .iter()
        .map(|p| packet_evidence(p, &snap.snapshot, now).expect("pkt ev"))
        .collect();
    let mut all_ev: Vec<Evidence> = derived
        .into_iter()
        .chain(pkt_ev.iter().cloned())
        .chain(external.iter().cloned())
        .collect();
    all_ev.sort_by_key(|e| e.id);

    let provider = harness::Scripted {
        answer,
        calls: RefCell::new(Vec::new()),
    };
    let ledger = harness::Recorder {
        storage: &storage,
        kept: RefCell::default(),
    };
    let budgets = Budgets::default();
    let router = harness::router(&provider, &ledger, run_id, &budgets);
    let execution = Execution::default();
    let engine = Engine {
        router,
        snap,
        plan: &planned,
        packets: &packets,
        packet_evidence: &pkt_ev,
        facts: &facts,
        evidence: &all_ev,
        known: Vec::new(),
        batch_tokens: 48_000,
        batch_units: usize::MAX,
        risk_audit: true,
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
        invariants: InvariantSettings::default(),
        execution: &execution,
        fork: HeadFork::SameRepo,
        isolated_runner: None,
        cancel_flag: None,
        requirements: None,
        redactor: sych_core::Redactor::builtin(),
    };
    let outcome = engine.run().await;
    let calls = provider.calls.borrow().clone();
    let (result, report) = finish_report(
        ReportParts {
            snap,
            run_id,
            now,
            planned: &planned,
            policy_snap,
            facts,
            packets,
            external,
            all_ev,
        },
        &outcome,
    );
    (outcome, calls, result, report)
}

fn build_run_packets(
    snap: &LocalSnapshot,
    run_id: RunId,
    policy_snapshot_id: &PolicySnapshotId,
    planned: &ReviewPlan,
    facts: &RunFacts,
    effective: &EffectiveConfig,
) -> Vec<EvidencePacket> {
    build_packets(
        &BrokerInput {
            run_id,
            snapshot_id: &snap.snapshot.id,
            policy_snapshot_id,
            access_scope: "test",
            plan: planned,
            manifest: &snap.manifest,
            facts: &[],
            syntax: &facts.syntax,
            ci: &facts.ci,
            head_compiled: false,
            ledger: &facts.ledger,
            lint: &facts.lint,
            architecture: &[],
            db_schema: &[],
            error_contracts: facts.error_contracts.as_ref(),
            deploy_context: facts.deploy_context.as_ref(),
            invariants: None,
            limits: BrokerLimits::from_settings(&effective.repository.config.context),
            seed_mode: SeedMode::DiffHunks,
        },
        snap,
    )
}

fn prepare_inputs(
    snap: &LocalSnapshot,
    lint: Vec<LintFacts>,
    ci: Vec<CiFacts>,
    now: Timestamp,
) -> (
    EffectiveConfig,
    PolicySnapshot,
    RunFacts,
    Vec<Evidence>,
    Vec<Evidence>,
) {
    let trusted = snap.policy_files(SourceSide::TargetTip).expect("trusted");
    let effective = EffectiveConfig::build(
        &ServerInput {
            origin: "<defaults>",
            text: None,
        },
        &PolicyInput {
            origin: "target",
            files: &trusted,
        },
    )
    .expect("effective");
    let policy_snap = effective
        .policy_snapshot(
            PolicySource::TrustedRef {
                ref_name: "target".into(),
                commit: snap.snapshot.target_tip.clone(),
            },
            now,
        )
        .expect("policy snap");
    let syn = syntax::collect(snap, &effective.repository.effects);
    let ec = error_contract::collect(
        snap,
        &effective.repository.config.error_contracts,
        &syn,
        &[],
        &lint,
        &ci,
    );
    let derived: Vec<Evidence> = syn
        .iter()
        .map(|s| s.to_evidence(&snap.snapshot, now).expect("ev"))
        .chain(
            lint.iter()
                .map(|l| l.to_evidence(&snap.snapshot, now).expect("ev")),
        )
        .chain(
            ec.as_ref()
                .map(|e| e.to_evidence(&snap.snapshot, now).expect("ev")),
        )
        .collect();
    let external: Vec<Evidence> = ci
        .iter()
        .map(|c| c.to_evidence(&snap.snapshot, now).expect("ev"))
        .collect();
    let facts = RunFacts {
        schema_version: SchemaVersion,
        semantic: Vec::new(),
        syntax: syn,
        ci,
        ci_checks: Vec::new(),
        ledger: EffectLedger::default(),
        lint,
        architecture: Vec::new(),
        db_schema: Vec::new(),
        error_contracts: ec,
        deploy_context: None,
        invariants: None,
        runtime_comparisons: Vec::new(),
        runtime_decisions: Vec::new(),
        schema_refs: Vec::new(),
    };
    (effective, policy_snap, facts, derived, external)
}

struct ReportParts<'a> {
    snap: &'a LocalSnapshot,
    run_id: RunId,
    now: Timestamp,
    planned: &'a ReviewPlan,
    policy_snap: PolicySnapshot,
    facts: RunFacts,
    packets: Vec<EvidencePacket>,
    external: Vec<Evidence>,
    all_ev: Vec<Evidence>,
}

fn finish_report(parts: ReportParts<'_>, outcome: &Outcome) -> (ReviewResult, Report) {
    let ext_manifest = ExternalInputManifest::freeze(
        &parts.snap.snapshot.id,
        &parts.policy_snap.id,
        &parts.external,
        parts.now,
    )
    .expect("ext");
    let ev_manifest =
        EvidenceManifest::freeze(&ext_manifest, &parts.all_ev, parts.now).expect("ev manifest");
    let reduced = reduce(&ReduceInput {
        plan: parts.planned,
        assessments: &outcome.assessments,
        evidence: &parts.all_ev,
        findings: &outcome.findings,
        candidates: &outcome.candidates,
        task_gaps: &outcome.gaps,
        questions: &outcome.questions,
        outcome: ExecutionOutcome::PlanExecuted,
        attention_threshold: DEFAULT_ATTENTION_THRESHOLD,
        now: parts.now,
        block_on: &[],
    });
    let result = finalize(
        RunInfo {
            run_id: parts.run_id,
            result_id: ResultId::new_v7(),
            review_revision: 1,
            parent_result_id: None,
            usage: UsageSummary::default(),
            provenance: Provenance {
                engine_version: "test".into(),
                model_adapters: vec!["fixture".into()],
            },
            created_at: parts.now,
            language: ReviewLanguage::En,
            target: None,
            routing: None,
        },
        parts.planned,
        &parts.policy_snap,
        &ev_manifest,
        ExecutionOutcome::PlanExecuted,
        reduced,
    );
    let report = Report {
        snapshot: Some(parts.snap.snapshot.clone()),
        diff_manifest: Some(parts.snap.manifest.clone()),
        policy: parts.policy_snap,
        policy_review: PolicyReview {
            schema_version: SchemaVersion,
            provenance: Vec::new(),
            diff: PolicyDiff::default(),
        },
        external_input_manifest: ext_manifest,
        evidence_manifest: ev_manifest,
        evidence: parts.all_ev,
        semantic_facts: parts.facts.semantic,
        syntax_facts: parts.facts.syntax,
        ci_facts: parts.facts.ci,
        ci_checks: parts.facts.ci_checks,
        effect_ledger: parts.facts.ledger,
        lint_facts: parts.facts.lint,
        architecture_facts: parts.facts.architecture,
        db_schema_facts: parts.facts.db_schema,
        error_contract_facts: parts.facts.error_contracts,
        deploy_context_facts: parts.facts.deploy_context,
        invariant_facts: parts.facts.invariants,
        runtime_comparisons: parts.facts.runtime_comparisons,
        runtime_decisions: parts.facts.runtime_decisions,
        context_packets: parts.packets,
        review_result: result.clone(),
    };
    (result, report)
}

pub fn record_prompt(request: &ModelRequest) {
    let text = request
        .messages
        .iter()
        .filter(|m| m.speaker == Speaker::User)
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    SEEN_PROMPTS.with(|p| p.borrow_mut().push((request.schema_name.clone(), text)));
}

pub fn empty_review_or_discovery(request: &ModelRequest) -> Value {
    let (id, line) = first_ref(request, "HEAD");
    if request.schema_name == "review" {
        json!({
            "assessments": [{
                "obligation_id": "ob-1",
                "applicability": "APPLIES",
                "proposed_status": "SUPPORTED",
                "criterion_results": [{
                    "criterion_id": "c-1",
                    "status": "MET",
                    "anchors": [{"ref_id": id, "start_line": line, "end_line": line}],
                    "evidence_ids": ["ev-1"]
                }],
                "evidence_ids": ["ev-1"],
                "rationale": "ok",
                "limitations": [],
                "missing_inputs": [],
                "not_applicable_basis": null,
                "violating_case": null
            }],
            "candidates": [],
            "context_requests": [],
            "unresolved_questions": []
        })
    } else {
        json!({"candidates": [], "context_requests": [], "unresolved_questions": []})
    }
}
