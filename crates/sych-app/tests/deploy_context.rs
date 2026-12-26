//! End-to-end tests for deployment & observability context:
//! 1. Scripted model provider captures actual outgoing `ModelRequest.messages` and proves
//!    renamed metric -> unchanged alert enters model input while unrelated services and all
//!    secret values stay out.
//! 2. `review::run_local_cli` with `--models fake` produces `EvidenceKind::Infrastructure`
//!    pinned to `HEAD` & `TARGET_TIP`, renders Markdown, and round-trips through `sych show`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::Deserialize;
use sych_adapters::deploy_context;
use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::syntax;
use sych_app::analysis::{DiscoveryScope, Engine, HeadFork, ReviewScope};
use sych_app::args::{Comparison, ModelSelection, Switch};
use sych_app::render;
use sych_app::review::{self, Gate, Parent, Request};
use sych_app::storage;
use sych_core::analysis::{PriorRevisionContext, packet_evidence};
use sych_core::broker::{
    BrokerInput, EvidencePacket, Limits as BrokerLimits, SeedMode, build_packets,
};
use sych_core::config::{
    AggregationMode, Budgets, Execution, RepositoryPolicy, RunMode, ServerConfig,
};
use sych_core::effects::EffectLedger;
use sych_core::invariants::InvariantSettings;
use sych_core::model::{ModelReply, ModelRequest, ProviderError};
use sych_core::{
    Evidence, EvidenceKind, PolicySnapshotId, ReportView, ReviewLanguage, ReviewPlan, RunFacts,
    RunId, SnapshotHeadKind, SourceSide, Timestamp, plan, sha256,
};
use sych_storage::{Partition, Storage, TENANT_LOCAL};
use tempfile::TempDir;
use tokio::task::spawn_blocking;

mod harness;

use harness::{Recorder, Scripted, database, git, router, supported_and_empty};

const SECRET_DOC: &str = "e2e-k8s-secret-doc-canary-9191";
const SECRET_ENV_PASS: &str = "e2e-env-db-password-canary-8282";
const SECRET_ENV_CUSTOM: &str = "e2e-env-custom-cred-canary-7373";
const SECRET_TFVARS: &str = "e2e-tfvars-secret-canary-6464";

const BILLING_DEPLOY_YAML: &str = "\
apiVersion: apps/v1
kind: Deployment
metadata:
  name: billing
  namespace: prod
spec:
  template:
    metadata:
      labels:
        app: billing
    spec:
      serviceAccountName: billing-sa
      containers:
        - name: billing
          image: ghcr.io/acme/billing:1.0.0
";

const ALERTS_YAML: &str = "\
groups:
  - name: service-alerts
    rules:
      - alert: OrdersProcessingStalled
        expr: increase(orders_processed_total[15m]) == 0
        for: 10m
      - alert: BillingChargeFailures
        expr: increase(billing_charge_errors_total[15m]) > 5
        for: 5m
";

thread_local! {
    static OUTGOING: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn capture_request(request: &ModelRequest) -> Result<ModelReply, ProviderError> {
    OUTGOING.with(|buf| {
        buf.borrow_mut()
            .extend(request.messages.iter().map(|m| m.content.clone()));
    });
    supported_and_empty(request)
}

fn write_file(root: &Path, rel: &str, body: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }

    fs::write(full, body).expect("write");
}

fn orders_deploy_yaml() -> String {
    format!(
        "\
apiVersion: apps/v1
kind: Deployment
metadata:
  name: orders
  namespace: prod
  labels:
    app: orders
spec:
  template:
    metadata:
      labels:
        app: orders
    spec:
      serviceAccountName: orders-sa
      containers:
        - name: orders
          image: ghcr.io/acme/orders:1.0.0
          ports:
            - containerPort: 8080
          env:
            - name: DB_PASSWORD
              value: \"{SECRET_ENV_PASS}\"
            - name: UNUSUAL_CUSTOM_CRED
              value: \"{SECRET_ENV_CUSTOM}\"
---
apiVersion: v1
kind: Secret
metadata:
  name: orders-creds
  namespace: prod
stringData:
  api_key: \"{SECRET_DOC}\"
"
    )
}

fn build_monorepo() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let d = dir.path();
    git(d, &["init", "-q", "-b", "main"]);
    write_file(
        d,
        "services/orders/Cargo.toml",
        "[package]\nname = \"orders\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write_file(
        d,
        "services/orders/src/metrics.rs",
        "pub fn on_order() {\n    metrics::counter!(\"orders_processed_total\");\n}\n",
    );
    write_file(
        d,
        "services/billing/Cargo.toml",
        "[package]\nname = \"billing\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write_file(
        d,
        "services/billing/src/metrics.rs",
        "pub fn on_billing() {\n    metrics::counter!(\"billing_charge_errors_total\");\n}\n",
    );
    write_file(d, "deploy/orders/deployment.yaml", &orders_deploy_yaml());
    write_file(
        d,
        "deploy/orders/prod.tfvars",
        &format!("secret_token = \"{SECRET_TFVARS}\"\n"),
    );
    write_file(d, "deploy/billing/deployment.yaml", BILLING_DEPLOY_YAML);
    write_file(d, "monitoring/alerts.yaml", ALERTS_YAML);
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "base"]);

    write_file(
        d,
        "services/orders/src/metrics.rs",
        "pub fn on_order() {\n    metrics::counter!(\"orders_completed_total\");\n}\n",
    );
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "rename orders metric"]);
    dir
}

async fn capture_prompt(repo: &Path, enabled: bool) -> (String, String, u128) {
    let snap = LocalSnapshot::capture(&SnapshotRequest {
        repo,
        base: "HEAD~1",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snapshot");
    let server = ServerConfig::engine_default();
    let policy_files = snap.policy_files(SourceSide::TargetTip).expect("policy");
    let mut policy = RepositoryPolicy::parse(&policy_files, &server).expect("policy");
    policy.config.deploy_context.enabled = enabled;

    let started = Instant::now();
    let dc = deploy_context::collect(
        &snap,
        &policy.config.deploy_context,
        &[],
        &[],
        &[],
        &[],
        None,
    );
    let elapsed_us = started.elapsed().as_micros();

    let dc_ev = dc
        .as_ref()
        .map(|d| d.to_evidence(&snap.snapshot, Timestamp::now()).expect("ev"));
    let facts = RunFacts {
        syntax: syntax::collect(&snap, &policy.effects),
        deploy_context: dc,
        ..RunFacts::default()
    };
    let review_plan = plan(&snap.snapshot.id, &snap.manifest, &policy, &facts);
    let store_dir = database::TestDir::new().await;
    let store = store_dir.config();
    Storage::migrate(store).await.expect("migrate");
    let storage = Storage::open(store).await.expect("open");
    let policy_id = PolicySnapshotId(sha256(b"policy"));
    let handle = storage
        .begin_run(
            &Partition {
                tenant_id: TENANT_LOCAL.into(),
                access_scope: snap.snapshot.repository.clone(),
            },
            "deploy-context-e2e",
            &snap.snapshot.id,
            &policy_id,
            Timestamp::now(),
        )
        .await
        .expect("run");
    let run_id = handle.id;
    let packets = build_packets(
        &BrokerInput {
            run_id,
            snapshot_id: &snap.snapshot.id,
            policy_snapshot_id: &policy_id,
            access_scope: &snap.snapshot.repository,
            plan: &review_plan,
            manifest: &snap.manifest,
            facts: &[],
            syntax: &facts.syntax,
            ci: &[],
            head_compiled: false,
            ledger: &EffectLedger::default(),
            lint: &[],
            architecture: &[],
            db_schema: &[],
            error_contracts: None,
            deploy_context: facts.deploy_context.as_ref(),
            invariants: None,
            limits: BrokerLimits::from_settings(&policy.config.context),
            seed_mode: SeedMode::DiffHunks,
        },
        &snap,
    );
    let packet_ev: Vec<_> = packets
        .iter()
        .map(|p| packet_evidence(p, &snap.snapshot, Timestamp::now()).expect("hash"))
        .collect();
    let mut all_ev = packet_ev.clone();
    if let Some(ev) = dc_ev {
        all_ev.push(ev);
    }

    let prompt = run_scripted_engine_with(
        &storage,
        run_id,
        CaptureInputs {
            snap: &snap,
            plan: &review_plan,
            packets: &packets,
            packet_ev: &packet_ev,
            facts: &facts,
            all_ev: &all_ev,
        },
    )
    .await;
    let head_short = snap.snapshot.head.hex()[..12].to_owned();
    (prompt, head_short, elapsed_us)
}

struct CaptureInputs<'a> {
    snap: &'a LocalSnapshot,
    plan: &'a ReviewPlan,
    packets: &'a [EvidencePacket],
    packet_ev: &'a [Evidence],
    facts: &'a RunFacts,
    all_ev: &'a [Evidence],
}

async fn run_scripted_engine_with(
    storage: &Storage,
    run_id: RunId,
    inputs: CaptureInputs<'_>,
) -> String {
    OUTGOING.with(|buf| buf.borrow_mut().clear());
    let provider = Scripted {
        answer: capture_request,
        calls: RefCell::new(Vec::new()),
    };
    let ledger = Recorder {
        storage,
        kept: RefCell::default(),
    };
    let execution = Execution::default();
    let engine = Engine {
        router: router(&provider, &ledger, run_id, &Budgets::default()),
        snap: inputs.snap,
        plan: inputs.plan,
        packets: inputs.packets,
        packet_evidence: inputs.packet_ev,
        facts: inputs.facts,
        evidence: inputs.all_ev,
        known: Vec::new(),
        batch_tokens: 14_000,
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
        security: true,
        prior_revision: &PriorRevisionContext::default(),
        invariants: InvariantSettings::default(),
        execution: &execution,
        fork: HeadFork::SameRepo,
        isolated_runner: None,
        cancel_flag: None,
    };
    let _ = engine.run().await;
    OUTGOING.with(|buf| buf.borrow().join("\n"))
}

#[tokio::test(flavor = "current_thread")]
async fn outgoing_prompt_surfaces_unchanged_alert_and_excludes_billing_and_secrets() {
    let dir = build_monorepo();
    let (prompt, head_short, _) = capture_prompt(dir.path(), true).await;
    assert!(!prompt.is_empty(), "expected at least one model request");
    assert!(prompt.contains("OrdersProcessingStalled"), "{prompt}");
    assert!(prompt.contains("orders_processed_total"), "{prompt}");
    assert!(
        prompt.contains(&head_short),
        "revision OID missing from prompt: {prompt}"
    );
    assert!(
        prompt.contains("MISSING_PERMISSION_DECLARATIONS"),
        "missing context not explicit in prompt: {prompt}"
    );
    assert!(
        !prompt.contains("billing") && !prompt.contains("BillingChargeFailures"),
        "unrelated service leaked into prompt: {prompt}"
    );
    for canary in [
        SECRET_DOC,
        SECRET_ENV_PASS,
        SECRET_ENV_CUSTOM,
        SECRET_TFVARS,
    ] {
        assert!(
            !prompt.contains(canary),
            "secret canary `{canary}` leaked into outgoing prompt"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn local_cli_review_persists_deploy_context_evidence_and_renders_markdown_without_secrets() {
    let dir = build_monorepo();
    let store_dir = database::TestDir::new().await;
    let store = store_dir.config().clone();
    Storage::migrate(&store).await.expect("migrate");

    let req = Request {
        comparison: Comparison {
            repo: dir.path().to_path_buf(),
            base: "HEAD~1".into(),
            head: "HEAD".into(),
            diff_base: None,
            fork: false,
        },
        head_kind: SnapshotHeadKind::Committed,
        project: None,
        project_max_units: None,
        continue_project: None,
        compare: None,
        config: None,
        policy_ref: None,
        semantic: Switch::Off,
        models: Some(ModelSelection::Fake),
        deep: false,
        depth: None,
        budget_override: None,
        run_mode: RunMode::PersonalLocal,
        risk_audit: false,
        verify: false,
        fake_responses: None,
        ci_facts: Vec::new(),
        ci_manifest: None,
        ci_imported: Vec::new(),
        ci_checks: Vec::new(),
        fetch_ci_checks: Switch::Off,
        remote_ci: None,
        ci_gaps: Vec::new(),
        checks: Vec::new(),
        execution: None,
        isolated_runner: None,
        cancel_flag: None,
        intent: None,
        intent_file: None,
        remote_repository: None,
        repository_full_name: None,
        target_ref: None,
        head_ref: None,
        target: None,
        replay: None,
        verification_stage_case: None,
        scripted_provider: None,
        parent: Parent::None,
        waivers: Vec::new(),
        schema_lint: None,
        db_dsn: None,
        db_model_manifest: None,
        prior_revision: PriorRevisionContext::default(),
        gate: Gate::Run,
    };

    let eval_out = spawn_blocking({
        let store = store.clone();
        move || review::run_with_candidates(&req, Some(store))
    })
    .await
    .expect("join")
    .expect("review runs");
    let report = eval_out.report;
    let dc = report
        .deploy_context_facts
        .as_ref()
        .expect("deploy_context_facts present");
    assert_eq!(dc.services.len(), 1);
    assert_eq!(dc.services[0].name, "orders");
    assert_eq!(dc.alert_references.len(), 1);
    assert!(
        report.evidence.iter().any(|e| {
            e.kind == EvidenceKind::Infrastructure && e.producer.name == "sych-deploy-context"
        }),
        "{:?}",
        report.evidence
    );

    let view = ReportView::from_result(&report.review_result, report.snapshot.as_ref());
    let md = render::markdown(&report, &view);
    assert!(
        md.contains("## Deployment and observability context"),
        "{md}"
    );
    assert!(md.contains("OrdersProcessingStalled"), "{md}");
    assert!(md.contains("MISSING\\_PERMISSION\\_DECLARATIONS"), "{md}");
    for canary in [
        SECRET_DOC,
        SECRET_ENV_PASS,
        SECRET_ENV_CUSTOM,
        SECRET_TFVARS,
    ] {
        assert!(!md.contains(canary), "secret leaked in Markdown: {canary}");
    }

    let open = Storage::open(&store).await.expect("open");
    let loaded = storage::report_of(&open, TENANT_LOCAL, report.review_result.run_id)
        .await
        .expect("saved report loads");
    assert_eq!(loaded.deploy_context_facts, report.deploy_context_facts);
}

#[derive(Deserialize)]
struct EvalCaseFixture {
    id: String,
    base: BTreeMap<String, String>,
    head: BTreeMap<String, String>,
}

fn materialize_eval_case(path: &Path) -> (String, TempDir) {
    let raw = fs::read_to_string(path).expect("read fixture");
    let case: EvalCaseFixture = serde_saphyr::from_str(&raw).expect("parse fixture");
    let dir = tempfile::tempdir().expect("tempdir");
    let d = dir.path();
    git(d, &["init", "-q", "-b", "main"]);
    for (rel, body) in &case.base {
        write_file(d, rel, body);
    }
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "base"]);
    for (rel, body) in &case.head {
        write_file(d, rel, body);
    }
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "head"]);
    (case.id, dir)
}

#[tokio::test(flavor = "current_thread")]
async fn measure_eval_regression_cases() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("eval/quality/dev");
    let cases = [
        (
            "obs-renamed-metric-alert-unsafe.yaml",
            "OrdersProcessingStalled",
            "billing",
            Some("eval-canary-secret-never-sent"),
        ),
        (
            "obs-renamed-metric-alert-safe.yaml",
            "OrdersProcessingStalled",
            "billing",
            None,
        ),
        (
            "obs-renamed-metric-alert-unknown.yaml",
            "MISSING_OBSERVABILITY_CONTRACTS",
            "billing",
            None,
        ),
        (
            "k8s-rbac-permission-unsafe.yaml",
            "orders-reader",
            "billing-secrets-admin",
            None,
        ),
        (
            "k8s-rbac-permission-safe.yaml",
            "orders-reader",
            "billing-secrets-admin",
            None,
        ),
    ];

    for (file, expected_signal, forbidden_service, forbidden_secret) in cases {
        let (id, dir) = materialize_eval_case(&root.join(file));
        let (base_prompt, _, _) = capture_prompt(dir.path(), false).await;
        let (treat_prompt, _, collect_us) = capture_prompt(dir.path(), true).await;

        let base_has_signal = base_prompt.contains(expected_signal);
        let treat_has_signal = treat_prompt.contains(expected_signal);
        assert!(
            treat_has_signal,
            "{id}: expected `{expected_signal}` in treatment prompt"
        );
        assert!(
            !treat_prompt.contains(forbidden_service),
            "{id}: unrelated service `{forbidden_service}` leaked"
        );
        if let Some(secret) = forbidden_secret {
            assert!(
                !treat_prompt.contains(secret),
                "{id}: secret `{secret}` leaked"
            );
        }

        let delta_bytes = treat_prompt.len().saturating_sub(base_prompt.len());
        eprintln!(
            "MEASURE {id} | base_visible={base_has_signal} | treat_visible={treat_has_signal} | \
             base_bytes={} | treat_bytes={} | delta_bytes=+{delta_bytes} | collect_us={collect_us}",
            base_prompt.len(),
            treat_prompt.len()
        );
    }
}
