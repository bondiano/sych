//! End-to-end tests for `#289` business-invariant review & focused verification:
//! - Source-backed dual-anchor linkage (`invariant_sources` + `affected_changes`)
//! - Separation of `ExecutedRegression`, `StaticRegression`, and `Hypothesis`
//! - Explicit per-pass attempt, cost, and timeout caps (`INVARIANT_LIMIT_REACHED`)
//! - Default no-execution boundary (`static_only`), disabled execution, and fork refusal
//! - Persistence, Markdown rendering, and `fast_static` depth skipping
//! - Deterministic A/B measurement across 10 paired regression fixtures.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};

use sych_app::args::{Comparison, ModelSelection, Switch};
use sych_app::render;
use sych_app::review::{self, Gate, Parent, Request};
use sych_app::storage;
use sych_core::analysis::PriorRevisionContext;
use sych_core::config::{Execution, RunMode};
use sych_core::invariants::{InvariantSettings, InvariantVerificationKind, InvariantVerifyMode};
use sych_core::model::{ModelReply, ModelRequest};
use sych_core::{
    EvidenceKind, ReportView, ReviewDepthMode, SnapshotHeadKind, Support, Timestamp,
    VerificationStatus,
};
use sych_storage::{Storage, TENANT_LOCAL};
use tempfile::TempDir;
use tokio::task::spawn_blocking;

mod harness;
#[path = "invariants_pass/providers.rs"]
mod providers;
#[path = "invariants_pass/support.rs"]
mod support;

use harness::database;
use providers::{
    enabled_docker_execution, idempotency_executed_provider, state_static_and_hypothesis_provider,
};
use support::{RunOptions, empty_discovery, materialize_eval_case, repo_of, run_invariants_engine};

thread_local! {
    static CAPTURED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

static TICK: AtomicI64 = AtomicI64::new(1_700_000_000);

fn advancing_clock() -> Timestamp {
    let secs = TICK.fetch_add(120, Ordering::SeqCst);
    Timestamp::from_second(secs).expect("ts")
}

fn eval_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("eval/quality/dev")
}

fn state_transition_repo() -> TempDir {
    let (_, dir) =
        materialize_eval_case(&eval_dir().join("rust-state-transition-guard-unsafe.yaml"));
    dir
}

fn idempotency_repo() -> TempDir {
    let (_, dir) = materialize_eval_case(&eval_dir().join("rust-retry-idempotency-unsafe.yaml"));
    dir
}

#[tokio::test(flavor = "current_thread")]
async fn static_mode_separates_confirmed_regression_from_hypothesis_with_dual_anchors() {
    let dir = state_transition_repo();
    let run = run_invariants_engine(
        dir.path(),
        state_static_and_hypothesis_provider,
        RunOptions::default(),
    )
    .await;

    assert!(
        run.calls.iter().any(|c| c == "business_invariant_review"),
        "expected invariant pass to run: {:?}",
        run.calls
    );
    assert_eq!(run.outcome.findings.len(), 1);
    let confirmed = &run.outcome.findings[0];
    let link = confirmed
        .invariant
        .as_ref()
        .expect("confirmed invariant link");
    assert_eq!(
        link.verification_kind,
        InvariantVerificationKind::StaticRegression
    );
    assert!(
        !link.invariant_sources.is_empty(),
        "missing invariant sources"
    );
    assert!(
        !link.affected_changes.is_empty(),
        "missing affected changes"
    );

    let unresolved: Vec<_> = run
        .outcome
        .candidates
        .iter()
        .filter(|c| c.verification_status == VerificationStatus::Unresolved)
        .collect();
    assert_eq!(unresolved.len(), 1);
    let hyp = unresolved[0]
        .invariant
        .as_ref()
        .expect("hypothesis invariant link");
    assert_eq!(hyp.verification_kind, InvariantVerificationKind::Hypothesis);
    assert!(
        !hyp.invariant_sources.is_empty(),
        "missing hypothesis sources"
    );
    assert!(
        !hyp.affected_changes.is_empty(),
        "missing hypothesis changes"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn executed_counterexample_respects_no_execution_boundary_and_fork_refusal() {
    let dir = idempotency_repo();

    // 1. Default `static_only`: ExecutedCounterexample is rejected ("nothing was executed").
    let static_run = run_invariants_engine(
        dir.path(),
        idempotency_executed_provider,
        RunOptions::default(),
    )
    .await;
    assert!(
        static_run.outcome.findings.is_empty(),
        "static_only must reject ExecutedCounterexample"
    );
    assert!(
        static_run.outcome.candidates[0]
            .limitations
            .iter()
            .any(|l| l.contains("nothing was executed")),
        "{:?}",
        static_run.outcome.candidates[0].limitations
    );

    // 2. Opt-in `focused_test` with execution disabled preserves no-execution boundary.
    let mut focused_settings = InvariantSettings {
        verify_mode: InvariantVerifyMode::FocusedTest,
        verification_profile: Some("focused".into()),
        ..InvariantSettings::default()
    };
    let disabled_run = run_invariants_engine(
        dir.path(),
        idempotency_executed_provider,
        RunOptions {
            settings: focused_settings.clone(),
            execution: Execution::default(),
            fork: false,
            include_isolated_ci_failure: false,
            now_override: None,
        },
    )
    .await;
    assert!(
        disabled_run
            .outcome
            .gaps
            .iter()
            .any(|g| g.contains("INVARIANT_EXECUTION_DISABLED")),
        "{:?}",
        disabled_run.outcome.gaps
    );
    assert!(
        disabled_run.outcome.findings.is_empty(),
        "{:?}",
        disabled_run.outcome.findings
    );

    // 3. Opt-in `focused_test` on a fork refuses execution even when server execution is enabled.
    let fork_run = run_invariants_engine(
        dir.path(),
        idempotency_executed_provider,
        RunOptions {
            settings: focused_settings.clone(),
            execution: enabled_docker_execution(),
            fork: true,
            include_isolated_ci_failure: false,
            now_override: None,
        },
    )
    .await;
    assert!(
        fork_run
            .outcome
            .gaps
            .iter()
            .any(|g| g.contains("EXECUTION_REFUSED") && g.contains("fork")),
        "{:?}",
        fork_run.outcome.gaps
    );
    assert!(
        fork_run.outcome.findings.is_empty(),
        "{:?}",
        fork_run.outcome.findings
    );

    // 4. Opt-in with real head-bound isolated failing test evidence confirms ExecutedRegression.
    focused_settings.verification_profile = None;
    focused_settings.verify_mode = InvariantVerifyMode::ExistingTests;
    let exec_run = run_invariants_engine(
        dir.path(),
        idempotency_executed_provider,
        RunOptions {
            settings: focused_settings,
            execution: Execution::default(),
            fork: false,
            include_isolated_ci_failure: true,
            now_override: None,
        },
    )
    .await;
    assert_eq!(exec_run.outcome.findings.len(), 1);
    let f = &exec_run.outcome.findings[0];
    assert_eq!(f.support, Support::ExecutedCounterexample);
    assert_eq!(
        f.invariant.as_ref().expect("link").verification_kind,
        InvariantVerificationKind::ExecutedRegression
    );
}

#[tokio::test(flavor = "current_thread")]
async fn enforces_explicit_attempt_cost_and_timeout_limits_without_aborting_review() {
    let dir = state_transition_repo();

    // 1. max_attempts: 1 stops after proposal before verifier; candidates stay Hypothesis.
    let attempt_run = run_invariants_engine(
        dir.path(),
        state_static_and_hypothesis_provider,
        RunOptions {
            settings: InvariantSettings {
                max_attempts: Some(1),
                ..InvariantSettings::default()
            },
            ..RunOptions::default()
        },
    )
    .await;
    assert!(attempt_run.outcome.limit_reached);
    assert!(
        attempt_run
            .outcome
            .gaps
            .iter()
            .any(|g| g.contains("INVARIANT_LIMIT_REACHED") && g.contains("max_attempts")),
        "{:?}",
        attempt_run.outcome.gaps
    );
    assert!(
        attempt_run.outcome.findings.is_empty(),
        "{:?}",
        attempt_run.outcome.findings
    );
    assert_eq!(attempt_run.outcome.candidates.len(), 2);
    assert!(
        attempt_run
            .outcome
            .candidates
            .iter()
            .all(|c| c.verification_status == VerificationStatus::Unresolved)
    );

    // 2. max_cost_micro_usd: 5 stops after the first 10 micro-USD proposal call.
    let cost_run = run_invariants_engine(
        dir.path(),
        state_static_and_hypothesis_provider,
        RunOptions {
            settings: InvariantSettings {
                max_attempts: Some(10),
                max_cost_micro_usd: Some(5),
                ..InvariantSettings::default()
            },
            ..RunOptions::default()
        },
    )
    .await;
    assert!(cost_run.outcome.limit_reached);
    assert!(
        cost_run
            .outcome
            .gaps
            .iter()
            .any(|g| g.contains("INVARIANT_LIMIT_REACHED") && g.contains("max_cost_micro_usd")),
        "{:?}",
        cost_run.outcome.gaps
    );

    // 3. Advancing clock trips timeout_seconds cleanly.
    TICK.store(1_700_000_000, Ordering::SeqCst);
    let timeout_run = run_invariants_engine(
        dir.path(),
        state_static_and_hypothesis_provider,
        RunOptions {
            settings: InvariantSettings {
                timeout_seconds: Some(10),
                ..InvariantSettings::default()
            },
            now_override: Some(advancing_clock),
            ..RunOptions::default()
        },
    )
    .await;
    assert!(timeout_run.outcome.limit_reached);
    assert!(
        timeout_run
            .outcome
            .gaps
            .iter()
            .any(|g| g.contains("INVARIANT_LIMIT_REACHED") && g.contains("timeout_seconds")),
        "{:?}",
        timeout_run.outcome.gaps
    );
}

#[tokio::test(flavor = "current_thread")]
async fn cli_review_persists_invariants_renders_markdown_and_fast_static_skips_it() {
    let dir = state_transition_repo();
    let store_dir = database::TestDir::new().await;
    let store = store_dir.config().clone();
    Storage::migrate(&store).await.expect("migrate");

    let mut req = Request::new(
        Comparison {
            repo: dir.path().to_path_buf(),
            base: "HEAD~1".into(),
            head: "HEAD".into(),
            diff_base: None,
            fork: false,
        },
        Some(ModelSelection::Fake),
    );
    req.semantic = Switch::Off;
    req.risk_audit = false;
    req.verify = false;
    req.run_mode = RunMode::PersonalLocal;
    req.head_kind = SnapshotHeadKind::Committed;
    req.parent = Parent::None;
    req.prior_revision = PriorRevisionContext::default();
    req.gate = Gate::Run;

    let eval_out = spawn_blocking({
        let store = store.clone();
        move || review::run_with_candidates(&req, Some(store))
    })
    .await
    .expect("join")
    .expect("review runs");
    let report = eval_out.report;
    assert!(report.invariant_facts.is_some());
    assert!(
        report
            .evidence
            .iter()
            .any(|e| { e.kind == EvidenceKind::Contract && e.producer.name == "sych-invariants" }),
        "{:?}",
        report.evidence
    );

    let view = ReportView::from_result(&report.review_result, report.snapshot.as_ref());
    let md = render::markdown(&report, &view);
    assert!(md.contains("## Business invariants"), "{md}");
    assert!(md.contains("no-execution boundary preserved"), "{md}");
    assert!(md.contains("### Confirmed regressions"), "{md}");
    assert!(md.contains("### Unverified hypotheses"), "{md}");

    let open = Storage::open(&store).await.expect("open");
    let loaded = storage::report_of(&open, TENANT_LOCAL, report.review_result.run_id)
        .await
        .expect("load saved report");
    assert_eq!(loaded.invariant_facts, report.invariant_facts);

    // `fast_static` depth skips `business_invariants` and records it in `routing.skipped_checks`.
    let mut fast_req = Request::new(
        Comparison {
            repo: dir.path().to_path_buf(),
            base: "HEAD~1".into(),
            head: "HEAD".into(),
            diff_base: None,
            fork: false,
        },
        Some(ModelSelection::Fake),
    );
    fast_req.semantic = Switch::Off;
    fast_req.depth = Some(ReviewDepthMode::FastStatic);
    let fast_out = spawn_blocking({
        let store = store.clone();
        move || review::run_with_candidates(&fast_req, Some(store))
    })
    .await
    .expect("join")
    .expect("fast review runs");
    assert!(fast_out.report.invariant_facts.is_none());
    let routing = fast_out
        .report
        .review_result
        .routing
        .as_ref()
        .expect("routing");
    assert!(
        routing
            .skipped_checks
            .iter()
            .any(|s| s.check == "business_invariants"),
        "{:?}",
        routing.skipped_checks
    );
}

fn capture_prompts(request: &ModelRequest) -> ModelReply {
    CAPTURED.with(|buf| {
        buf.borrow_mut()
            .extend(request.messages.iter().map(|m| m.content.clone()));
    });
    empty_discovery()
}

#[tokio::test(flavor = "current_thread")]
async fn measure_invariant_eval_cases_ab() {
    let root = eval_dir();
    let cases = [
        ("rust-state-transition-guard-unsafe.yaml", "OrderStatus"),
        ("rust-state-transition-guard-safe.yaml", "OrderStatus"),
        ("ts-cache-invalidation-key-unsafe.yaml", "src/reader.ts"),
        ("ts-cache-invalidation-key-safe.yaml", "catalog-v2"),
        ("go-idempotency-dedup-unsafe.yaml", "idempotencyKey"),
        ("go-idempotency-dedup-safe.yaml", "idempotencyKey"),
        ("rust-retry-idempotency-unsafe.yaml", "src/gateway.rs"),
        ("rust-retry-idempotency-safe.yaml", "src/gateway.rs"),
        (
            "react-mutation-invalidation-unsafe.yaml",
            "invalidateQueries",
        ),
        ("react-mutation-invalidation-safe.yaml", "invalidateQueries"),
    ];

    for (file, expected_source_cue) in cases {
        let (id, dir) = materialize_eval_case(&root.join(file));

        CAPTURED.with(|b| b.borrow_mut().clear());
        let base = run_invariants_engine(
            dir.path(),
            capture_prompts,
            RunOptions {
                settings: InvariantSettings {
                    enabled: false,
                    ..InvariantSettings::default()
                },
                ..RunOptions::default()
            },
        )
        .await;
        let base_prompt = CAPTURED.with(|b| b.borrow().join("\n"));

        CAPTURED.with(|b| b.borrow_mut().clear());
        let treat = run_invariants_engine(dir.path(), capture_prompts, RunOptions::default()).await;
        let treat_prompt = CAPTURED.with(|b| b.borrow().join("\n"));

        let base_has = base_prompt.contains(expected_source_cue);
        let treat_has = treat_prompt.contains(expected_source_cue);
        assert!(
            treat.facts.invariants.is_some(),
            "{id}: expected invariant collector to trigger"
        );
        assert!(
            treat_has,
            "{id}: expected `{expected_source_cue}` in treatment prompts"
        );
        assert!(
            treat.calls.iter().any(|c| c == "business_invariant_review"),
            "{id}: expected business_invariant_review pass"
        );
        let delta_bytes = treat_prompt.len().saturating_sub(base_prompt.len());
        eprintln!(
            "MEASURE {id} | base_cue={base_has} | treat_cue={treat_has} | \
             base_calls={} | treat_calls={} | base_bytes={} | treat_bytes={} | \
             delta_bytes=+{delta_bytes} | collect_us={}",
            base.calls.len(),
            treat.calls.len(),
            base_prompt.len(),
            treat_prompt.len(),
            treat.collect_us
        );
    }

    // Verify unrelated change incurs zero extra calls and zero invariant facts.
    let unrelated = repo_of(
        &[(
            "src/math.rs",
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
        )],
        &[(
            "src/math.rs",
            "pub fn add(a: i32, b: i32) -> i32 { a + b + 0 }\n",
        )],
    );
    let clean =
        run_invariants_engine(unrelated.path(), capture_prompts, RunOptions::default()).await;
    assert!(clean.facts.invariants.is_none());
    assert!(
        !clean.calls.iter().any(|c| c == "business_invariant_review"),
        "unrelated PR must incur zero invariant pass calls: {:?}",
        clean.calls
    );
}
