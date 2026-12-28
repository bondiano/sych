//! End-to-end tests for `#367` structured `DIFF_BASE` vs `HEAD` runtime observations:
//! - Order total 900 -> 1000 change vs identical pair with distinct commit bindings
//! - Reordered identical events (`ORDER_CHANGED`), missing/duplicate/mismatched gaps
//! - Base startup/parse failure keeping usable head evidence; base cannot satisfy head-bound checks
//! - Opt-in isolation: legacy profiles unchanged; forks/disabled/unapproved start zero processes
//! - Redaction, truncation markers, paired fixtures, report snapshots, and policy non-interference.

#[path = "runtime_observations/snapshot.rs"]
mod snapshot;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{fs, slice};

use sych_adapters::execution::{IsolatedRunner, SideRunOutput, SideRunRequest};
use sych_app::args::{Comparison, ModelSelection, Switch};
use sych_app::render;
use sych_app::report_view;
use sych_app::review::{self, Request};
use sych_app::storage;
use sych_core::analysis::Context;
use sych_core::config::{
    EffectiveConfig, Execution, ExecutionProfile, PolicyFiles, PolicyInput, ProfileArg, ServerInput,
};
use sych_core::runtime_obs::{
    ComparisonGapCode, EventDiffKind, ObservationComparisonStatus, ScalarDiff, ScalarValue,
};
use sych_core::{
    CiFormat, Coverage, EvidenceManifest, ExternalInputManifest, Recommendation, Redactor,
    SourceSide, Timestamp, Validity,
};
use sych_storage::{Database, Storage, StoreConfig};
use tempfile::TempDir;

struct FixtureRunner {
    calls: AtomicUsize,
    base: Result<String, String>,
    head: Result<String, String>,
}

impl FixtureRunner {
    fn pair(base: Result<String, String>, head: Result<String, String>) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            base,
            head,
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl IsolatedRunner for FixtureRunner {
    fn run_side(&self, req: &SideRunRequest<'_>) -> Result<SideRunOutput, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let stdout = match req.side {
            SourceSide::DiffBase => self.base.clone()?,
            SourceSide::Head => self.head.clone()?,
            SourceSide::TargetTip => unreachable!("unexpected side"),
        };
        Ok(SideRunOutput {
            stdout,
            exit: None,
            left_out: 0,
            artifacts: Vec::new(),
        })
    }
}

fn fixture_text(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("fixtures/runtime_observations")
        .join(name);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn git_repo(base_src: &str, head_src: &str) -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let git = |args: &[&str]| {
        let ok = Command::new("git")
            .current_dir(dir.path())
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .expect("git")
            .success();
        assert!(ok, "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    fs::create_dir_all(dir.path().join("src")).expect("mkdir");
    fs::write(dir.path().join("src/order.rs"), base_src).expect("write base");
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "base"]);
    fs::write(dir.path().join("src/order.rs"), head_src).expect("write head");
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "head"]);
    dir
}

fn store_in(dir: &Path) -> StoreConfig {
    let store = StoreConfig {
        database: Database::Sqlite(dir.join("sych.db")),
        artifacts: dir.join("artifacts"),
    };
    storage::block_on(Storage::migrate(&store))
        .expect("runtime")
        .expect("migrate");
    store
}

fn execution_profile(structured: bool, report: CiFormat) -> Execution {
    Execution {
        enabled: true,
        allowed_profiles: vec!["checkout-obs".into()],
        profiles: BTreeMap::from([(
            "checkout-obs".into(),
            ExecutionProfile {
                image: "alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc"
                    .into(),
                executable: "/bin/sh".into(),
                args: vec![ProfileArg::Literal("scripts/observe-checkout.sh".into())],
                timeout_seconds: 60,
                report: Some(report),
                memory_mb: 512,
                cpu_millis: 1000,
                pids: 64,
                compare_base: true,
                structured_observations: structured,
                seed: Some("checkout-v1".into()),
                stability: None,
                expectations: Vec::new(),
                typed_checks: None,
                environment_recipe: None,
                platform: None,
            },
        )]),
        max_kept_checks_per_review: None,
        max_kept_check_seconds: None,
        remote_dispatch: None,
    }
}

fn run_review(
    repo: &Path,
    store_dir: &Path,
    exec: Execution,
    runner: Arc<FixtureRunner>,
    fork: bool,
) -> render::Report {
    let mut req = Request::new(
        Comparison {
            repo: repo.to_path_buf(),
            base: "HEAD~1".into(),
            head: "HEAD".into(),
            diff_base: None,
            fork,
        },
        Some(ModelSelection::Fake),
    );
    req.semantic = Switch::Off;
    req.execution = Some(exec);
    req.isolated_runner = Some(runner);
    review::run_with_candidates(&req, Some(store_in(store_dir)))
        .expect("review completes")
        .report
}

fn assert_order_total_policy_and_markdown(
    repo: &Path,
    report: &render::Report,
    identical_report: &render::Report,
) {
    let snap = report.snapshot.as_ref().expect("snapshot");
    let cmp = &report.runtime_comparisons[0];
    let base_ev_id = cmp.base_evidence_id.expect("base evidence id");
    let head_ev_id = cmp.head_evidence_id.expect("head evidence id");
    let base_ev = report
        .evidence
        .iter()
        .find(|e| e.id == base_ev_id)
        .expect("base evidence stored");
    let head_ev = report
        .evidence
        .iter()
        .find(|e| e.id == head_ev_id)
        .expect("head evidence stored");
    let mut ctx = Context::default();
    let head_ci = report
        .ci_facts
        .iter()
        .find(|f| f.side == Some(SourceSide::Head))
        .expect("head ci");
    let base_ci = report
        .ci_facts
        .iter()
        .find(|f| f.side == Some(SourceSide::DiffBase))
        .expect("base ci");
    assert!(!ctx.add_executed_test_evidence(head_ev, head_ci));
    assert!(!ctx.add_executed_test_evidence(base_ev, base_ci));
    assert!(!ctx.has_any_executed_counterexample());

    assert_eq!(
        identical_report.runtime_comparisons[0].status,
        ObservationComparisonStatus::Identical
    );
    assert_eq!(identical_report.runtime_comparisons[0].diffs, Vec::new());
    assert_eq!(
        report.review_result.recommendation,
        identical_report.review_result.recommendation
    );
    assert_eq!(
        report.review_result.coverage,
        identical_report.review_result.coverage
    );
    assert_eq!(
        report.review_result.blocked_by,
        identical_report.review_result.blocked_by
    );
    assert_eq!(report.review_result.blocked_by, Vec::new());
    assert_eq!(
        report.review_result.recommendation,
        Recommendation::NoBlockingFindingsInScope
    );
    assert_eq!(report.review_result.coverage, Coverage::CompleteForScope);

    let (view, _) = report_view::build(report, repo, Redactor::builtin());
    assert_eq!(view.runtime_comparisons.len(), 1);
    let md = render::markdown(report, &view);
    assert!(md.contains("## Runtime observations"), "{md}");
    assert!(md.contains("**CHANGED** `checkout_order_total`"), "{md}");
    assert!(
        md.contains("scalar `order_total`: base `900` -> head `1000`"),
        "{md}"
    );
    assert!(md.contains(&snap.diff_base.to_string()), "{md}");
    assert!(md.contains(&snap.head.to_string()), "{md}");
    assert!(md.contains(&base_ev_id.to_string()), "{md}");
    assert!(md.contains(&head_ev_id.to_string()), "{md}");
}

#[test]
fn paired_order_total_fixture_reports_diff_snapshot_and_never_alters_merge_policy() {
    let repo = git_repo(
        "pub fn order_total(sub: i64) -> i64 { sub - 100 }\n",
        "pub fn order_total(sub: i64) -> i64 { sub }\n",
    );
    let store = tempfile::tempdir().expect("store");
    let base_fixture = fixture_text("order-total-base.json");
    let head_fixture = fixture_text("order-total-head.json");

    let changed_runner = FixtureRunner::pair(Ok(base_fixture.clone()), Ok(head_fixture));
    let report = run_review(
        repo.path(),
        store.path(),
        execution_profile(true, CiFormat::RuntimeObservation),
        changed_runner,
        false,
    );

    let snap = report.snapshot.as_ref().expect("snapshot");
    assert_eq!(report.runtime_comparisons.len(), 1);
    let cmp = &report.runtime_comparisons[0];
    assert_eq!(cmp.status, ObservationComparisonStatus::Changed);
    assert_eq!(
        cmp.base_identity.as_ref().map(|i| (&i.commit_oid, i.side)),
        Some((&snap.diff_base, SourceSide::DiffBase))
    );
    assert_eq!(
        cmp.head_identity.as_ref().map(|i| (&i.commit_oid, i.side)),
        Some((&snap.head, SourceSide::Head))
    );
    assert!(
        cmp.diffs[0].scalar_diffs.contains(&ScalarDiff::Changed {
            field: "order_total".into(),
            base: ScalarValue::Integer(900),
            head: ScalarValue::Integer(1000),
        }),
        "{:?}",
        cmp.diffs
    );

    let base_ev_id = cmp.base_evidence_id.expect("base evidence id");
    let head_ev_id = cmp.head_evidence_id.expect("head evidence id");
    assert_ne!(base_ev_id, head_ev_id);
    let base_ev = report
        .evidence
        .iter()
        .find(|e| e.id == base_ev_id)
        .expect("base evidence stored");
    let head_ev = report
        .evidence
        .iter()
        .find(|e| e.id == head_ev_id)
        .expect("head evidence stored");
    assert_eq!(base_ev.binding.tested_oid, Some(snap.diff_base.clone()));
    assert_eq!(head_ev.binding.tested_oid, Some(snap.head.clone()));
    assert_eq!(base_ev.validity, Validity::Stale);
    assert_eq!(head_ev.validity, Validity::Valid);

    let identical_store = tempfile::tempdir().expect("store");
    let identical_runner = FixtureRunner::pair(Ok(base_fixture.clone()), Ok(base_fixture));
    let identical_report = run_review(
        repo.path(),
        identical_store.path(),
        execution_profile(true, CiFormat::RuntimeObservation),
        identical_runner,
        false,
    );
    assert_order_total_policy_and_markdown(repo.path(), &report, &identical_report);
}

#[test]
fn reordered_events_fixture_produces_order_changed_in_json_and_markdown() {
    let repo = git_repo(
        "pub fn relay() {}\n",
        "pub fn relay() { /* reordered */ }\n",
    );
    let store = tempfile::tempdir().expect("store");
    let runner = FixtureRunner::pair(
        Ok(fixture_text("events-reordered-base.json")),
        Ok(fixture_text("events-reordered-head.json")),
    );
    let report = run_review(
        repo.path(),
        store.path(),
        execution_profile(true, CiFormat::RuntimeObservation),
        runner,
        false,
    );

    let cmp = &report.runtime_comparisons[0];
    assert_eq!(cmp.status, ObservationComparisonStatus::Changed);
    let ev = cmp.diffs[0].event_diff.as_ref().expect("event diff");
    assert_eq!(ev.kind, EventDiffKind::OrderChanged);
    assert_eq!(ev.first_divergent_index, 0);

    let (view, _) = report_view::build(&report, repo.path(), Redactor::builtin());
    let md = render::markdown(&report, &view);
    assert!(md.contains("events `ORDER_CHANGED` at index 0"), "{md}");
    assert!(md.contains("`commit -> publish -> ack`"), "{md}");
    assert!(md.contains("`publish -> commit -> ack`"), "{md}");
}

#[test]
fn fork_and_base_failure_preserve_boundaries_and_documented_example_validates() {
    let repo = git_repo("pub fn x() -> i32 { 1 }\n", "pub fn x() -> i32 { 2 }\n");
    let store = tempfile::tempdir().expect("store");

    let fork_runner = FixtureRunner::pair(
        Ok(fixture_text("order-total-base.json")),
        Ok(fixture_text("order-total-head.json")),
    );
    let fork_report = run_review(
        repo.path(),
        store.path(),
        execution_profile(true, CiFormat::RuntimeObservation),
        Arc::clone(&fork_runner),
        true,
    );
    assert_eq!(fork_runner.calls(), 0, "fork must launch zero processes");
    assert_eq!(fork_report.runtime_comparisons, Vec::new());
    assert!(
        fork_report
            .review_result
            .unresolved_questions
            .iter()
            .any(|q| q.contains("EXECUTION_REFUSED")),
        "{:?}",
        fork_report.review_result.unresolved_questions
    );

    let fail_store = tempfile::tempdir().expect("store");
    let fail_runner = FixtureRunner::pair(
        Err("container failed to start".into()),
        Ok(fixture_text("order-total-head.json")),
    );
    let fail_report = run_review(
        repo.path(),
        fail_store.path(),
        execution_profile(true, CiFormat::RuntimeObservation),
        fail_runner,
        false,
    );
    let cmp = &fail_report.runtime_comparisons[0];
    assert_eq!(cmp.status, ObservationComparisonStatus::Incomplete);
    assert_eq!(cmp.gaps[0].code, ComparisonGapCode::BaseExecutionFailed);
    assert!(cmp.head_evidence_id.is_some());
    assert!(cmp.base_evidence_id.is_none());

    let example_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("examples/personal/runtime-observations.yaml");
    let yaml = fs::read_to_string(&example_path).expect("example readable");
    let effective = EffectiveConfig::build(
        &ServerInput {
            origin: "examples/personal/runtime-observations.yaml",
            text: Some(&yaml),
        },
        &PolicyInput {
            origin: "defaults",
            files: &PolicyFiles::default(),
        },
    )
    .expect("documented profile example validates cleanly");
    let profile = effective
        .server
        .execution
        .profiles
        .get("checkout-obs")
        .expect("checkout-obs profile");
    assert!(profile.structured_observations);
    assert!(profile.compare_base);
    assert_eq!(profile.report, Some(CiFormat::RuntimeObservation));
    assert_eq!(profile.seed.as_deref(), Some("checkout-v1"));
    assert!(!effective.server.execution.enabled);

    let head_ev = fail_report
        .evidence
        .iter()
        .find(|e| Some(e.id) == cmp.head_evidence_id)
        .expect("head evidence");
    let empty_ext = ExternalInputManifest::freeze(
        &fail_report.snapshot.as_ref().expect("snap").id,
        &fail_report.policy.id,
        &[],
        Timestamp::now(),
    )
    .expect("empty external");
    assert!(
        EvidenceManifest::freeze(&empty_ext, slice::from_ref(head_ev), Timestamp::now()).is_ok(),
        "DerivedLocal Environment evidence produced during analysis must freeze cleanly"
    );
}

#[test]
fn report_snapshots_match_golden_json_and_markdown_and_schema() {
    snapshot::assert_golden_snapshots();
}
