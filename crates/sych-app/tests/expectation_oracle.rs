//! End-to-end tests for `#370` head-blind executable expectation derivation, freezing,
//! field-scoped evaluation, missing-baseline handling, and execution/budget controls.

mod expectation_oracle {
    pub(crate) mod fixtures;
    pub(crate) mod helpers;
}

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use expectation_oracle::fixtures::{
    bad_oracle_draft, head_ci_with_canary, profile_and_healthz_draft, qty_oracle_reply,
};
use expectation_oracle::helpers::{
    RunOracleOpts, WorkspaceFixtureRunner, add_branch_commit, capture_snap_id,
    empty_discovery_rule, execution_config, init_repo, oracle_rule, req_check_rule,
    run_oracle_review, scripted, store_in,
};
use sych_app::quality::scripted_provider::ScriptedProvider;
use sych_app::{render, report_view};
use sych_core::publication::{SummaryContext, render_summary};
use sych_core::requirements::{RequirementRuntimeOutcome, RequirementRuntimeVerdict};
use sych_core::typed_checks::HttpMethod;
use sych_core::{CiFacts, Redactor};
use sych_storage::StoreConfig;

fn runtime_of(rep: &render::Report, idx: usize) -> &RequirementRuntimeOutcome {
    rep.review_result
        .requirements_check
        .as_ref()
        .expect("requirements_check")
        .rows[idx]
        .runtime_check
        .as_ref()
        .expect("runtime_check")
}

#[test]
fn quantity_limit_fixture_matches_conforming_and_catches_faulty_head() {
    let (repo_dir, base, head_ok) = init_repo(
        &[("api_spec.json", r#"{"max_qty": 999}"#)],
        &[("api_spec.json", r#"{"max_qty": 10}"#)],
    );
    let head_bug = add_branch_commit(
        repo_dir.path(),
        "feat/qty-bug",
        &base,
        &[("api_spec.json", r#"{"max_qty": 11}"#)],
        "buggy max_qty 11",
    );

    let req_dir = tempfile::tempdir().expect("req_dir");
    let excerpt = "Accept order quantities between 1 and 10 inclusive via POST /orders and reject quantities above 10 with HTTP 400.";
    let req_file = req_dir.path().join("task.md");
    fs::write(&req_file, format!("# Task\n\n- {excerpt}\n")).expect("write task.md");

    let provider = scripted(vec![
        oracle_rule(&[excerpt], &[], None, qty_oracle_reply(excerpt, 10)),
        empty_discovery_rule(),
        req_check_rule(&["REQ-1"]),
    ]);
    let runner = WorkspaceFixtureRunner::new();
    let store_ok = tempfile::tempdir().expect("store_ok");
    let ok_report = run_oracle_review(RunOracleOpts {
        repo: repo_dir.path(),
        store: store_in(store_ok.path()),
        base: &base,
        head: &head_ok,
        fork: false,
        req_file: &req_file,
        execution: execution_config(true, true, vec![HttpMethod::Post], vec!["/orders"]),
        provider: provider.clone(),
        runner: runner.clone(),
        max_attempts: None,
        ci_imported: Vec::new(),
    });
    let ok_row = &ok_report
        .review_result
        .requirements_check
        .as_ref()
        .expect("requirements_check")
        .rows[0];
    let ok_rt = ok_row.runtime_check.as_ref().expect("runtime_check");
    assert_eq!(
        ok_rt.verdict,
        RequirementRuntimeVerdict::IntendedChangeMatched
    );
    assert_eq!(ok_rt.supporting_excerpt.as_deref(), Some(excerpt));
    assert_eq!(ok_rt.field_outcomes.len(), 3);
    assert!(ok_rt.field_outcomes.iter().all(|f| f.head_passed));

    let store_bug = tempfile::tempdir().expect("store_bug");
    let bug_report = run_oracle_review(RunOracleOpts {
        repo: repo_dir.path(),
        store: store_in(store_bug.path()),
        base: &base,
        head: &head_bug,
        fork: false,
        req_file: &req_file,
        execution: execution_config(true, true, vec![HttpMethod::Post], vec!["/orders"]),
        provider,
        runner,
        max_attempts: None,
        ci_imported: Vec::new(),
    });
    let bug_row = &bug_report
        .review_result
        .requirements_check
        .as_ref()
        .expect("requirements_check")
        .rows[0];
    let bug_rt = bug_row.runtime_check.as_ref().expect("runtime_check");
    assert_eq!(
        bug_rt.verdict,
        RequirementRuntimeVerdict::RequirementMismatch
    );
    assert!(
        bug_rt
            .field_outcomes
            .iter()
            .any(|f| f.expectation_id == "exp-over" && !f.head_passed)
    );

    let (view, _) = report_view::build(&bug_report, repo_dir.path(), Redactor::builtin());
    let md = render::markdown(&bug_report, &view);
    assert!(md.contains("REQUIREMENT_MISMATCH"));
    let summary = render_summary(
        &bug_report.review_result,
        &[],
        &SummaryContext {
            marker: "<!-- sych -->",
            repo: Some("acme/orders"),
            head_sha: &head_bug,
            base_sha: &base,
            result_url: None,
            duration_seconds: Some(1),
            earlier: &[],
        },
    );
    assert!(summary.contains("REQUIREMENT_MISMATCH"));
}

struct OrdersHarness {
    repo: PathBuf,
    store: StoreConfig,
    base: String,
    req_file: PathBuf,
    runner: Arc<WorkspaceFixtureRunner>,
}

impl OrdersHarness {
    fn run(&self, head: &str, provider: Arc<ScriptedProvider>, ci: Vec<CiFacts>) -> render::Report {
        run_oracle_review(RunOracleOpts {
            repo: &self.repo,
            store: self.store.clone(),
            base: &self.base,
            head,
            fork: false,
            req_file: &self.req_file,
            execution: execution_config(true, true, vec![HttpMethod::Post], vec!["/orders"]),
            provider,
            runner: self.runner.clone(),
            max_attempts: None,
            ci_imported: ci,
        })
    }
}

#[test]
fn head_blindness_canary_check_frozen_cache_reuse_and_invalidation() {
    let (canary_a, canary_b, obs_canary) = (
        "CANARY_HEAD_A_DIFF_SECRET_9911",
        "CANARY_HEAD_B_DIFF_SECRET_8822",
        "CANARY_HEAD_OBS_SECRET_7733",
    );
    let (repo_dir, base, head_a) = init_repo(
        &[("api_spec.json", r#"{"max_qty": 999}"#)],
        &[
            ("api_spec.json", r#"{"max_qty": 10}"#),
            ("src/impl.rs", &format!("// {canary_a}\npub fn f() {{}}\n")),
        ],
    );
    let head_b = add_branch_commit(
        repo_dir.path(),
        "feat/oracle-b",
        &base,
        &[
            ("api_spec.json", r#"{"max_qty": 11}"#),
            ("src/impl.rs", &format!("// {canary_b}\npub fn f() {{}}\n")),
        ],
        "head b with different canary",
    );

    let req_dir = tempfile::tempdir().expect("req_dir");
    let excerpt_10 = "Accept order quantities between 1 and 10 inclusive via POST /orders.";
    let req_file = req_dir.path().join("task.md");
    fs::write(&req_file, format!("# Task\n\n- {excerpt_10}\n")).expect("write");
    let shared_store_dir = tempfile::tempdir().expect("shared_store");
    let harness = OrdersHarness {
        repo: repo_dir.path().to_path_buf(),
        store: store_in(shared_store_dir.path()),
        base: base.clone(),
        req_file: req_file.clone(),
        runner: WorkspaceFixtureRunner::new(),
    };
    let first_ci =
        head_ci_with_canary(capture_snap_id(repo_dir.path(), &base, &head_a), obs_canary);
    let second_ci =
        head_ci_with_canary(capture_snap_id(repo_dir.path(), &base, &head_b), obs_canary);

    // call_index = Some(0) enforces 1 oracle call across BOTH head_a and head_b;
    // none_prompt_contains guarantees 0 canaries reach expectation_oracle.
    let provider = scripted(vec![
        oracle_rule(
            &[excerpt_10],
            &[canary_a, canary_b, obs_canary],
            Some(0),
            qty_oracle_reply(excerpt_10, 10),
        ),
        empty_discovery_rule(),
        req_check_rule(&["REQ-1"]),
    ]);

    let rep_a = harness.run(&head_a, provider.clone(), vec![first_ci]);
    let rt_a = runtime_of(&rep_a, 0);
    assert_eq!(
        rt_a.verdict,
        RequirementRuntimeVerdict::IntendedChangeMatched
    );
    let digest_a = rt_a.cache_digest.clone().expect("cache_digest");

    let rep_b = harness.run(&head_b, provider, vec![second_ci]);
    let rt_b = runtime_of(&rep_b, 0);
    assert_eq!(rt_b.verdict, RequirementRuntimeVerdict::RequirementMismatch);
    assert_eq!(rt_b.cache_digest.as_ref(), Some(&digest_a));
    assert!(
        rep_b.review_result.usage_summary.model_attempts
            < rep_a.review_result.usage_summary.model_attempts
    );

    // Editing cited requirement text invalidates the frozen cache and triggers a fresh call.
    let excerpt_5 = "Accept order quantities between 1 and 5 inclusive via POST /orders.";
    fs::write(&req_file, format!("# Task\n\n- {excerpt_5}\n")).expect("rewrite");
    let provider_v2 = scripted(vec![
        oracle_rule(
            &[excerpt_5],
            &[canary_a],
            Some(0),
            qty_oracle_reply(excerpt_5, 5),
        ),
        empty_discovery_rule(),
        req_check_rule(&["REQ-1"]),
    ]);
    let rep_v2 = harness.run(&head_a, provider_v2, Vec::new());
    let rt_v2 = runtime_of(&rep_v2, 0);
    assert_ne!(rt_v2.cache_digest.as_ref(), Some(&digest_a));
    assert_eq!(
        rt_v2.verdict,
        RequirementRuntimeVerdict::RequirementMismatch
    );
}

#[test]
fn fabricated_quote_vague_and_unsupported_operations_start_zero_runners() {
    let (repo_dir, base, head) = init_repo(
        &[("api_spec.json", r#"{"max_qty": 999}"#)],
        &[("api_spec.json", r#"{"max_qty": 10}"#)],
    );
    let req_dir = tempfile::tempdir().expect("req_dir");
    let req_file = req_dir.path().join("task.md");
    fs::write(
        &req_file,
        "# Task\n\n\
         - Accept order quantities 1..=10 via POST /orders.\n\
         - Make the checkout flow feel delightful.\n\
         - Purge expired orders via DELETE /admin/purge.\n",
    )
    .expect("write");

    let runner = WorkspaceFixtureRunner::new();
    let store_dir = tempfile::tempdir().expect("store");
    let rep = run_oracle_review(RunOracleOpts {
        repo: repo_dir.path(),
        store: store_in(store_dir.path()),
        base: &base,
        head: &head,
        fork: false,
        req_file: &req_file,
        execution: execution_config(true, true, vec![HttpMethod::Post], vec!["/orders"]),
        provider: scripted(vec![
            oracle_rule(&[], &[], None, bad_oracle_draft()),
            empty_discovery_rule(),
            req_check_rule(&["REQ-1", "REQ-2", "REQ-3"]),
        ]),
        runner: runner.clone(),
        max_attempts: None,
        ci_imported: Vec::new(),
    });
    assert_eq!(
        runner.calls(),
        0,
        "invalid/rejected criteria must start 0 runner processes"
    );
    let rows = &rep
        .review_result
        .requirements_check
        .as_ref()
        .expect("req")
        .rows;
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows[0]
            .runtime_check
            .as_ref()
            .and_then(|r| r.gap_code.as_deref()),
        Some("FABRICATED_QUOTE")
    );
    assert_eq!(
        rows[1]
            .runtime_check
            .as_ref()
            .and_then(|r| r.gap_code.as_deref()),
        Some("VAGUE_OR_UNTESTABLE")
    );
    assert_eq!(
        rows[2]
            .runtime_check
            .as_ref()
            .and_then(|r| r.gap_code.as_deref()),
        Some("UNSUPPORTED_OPERATION")
    );
}

#[test]
fn field_scoped_separation_and_new_operation_without_baseline() {
    let (repo_dir, base, head_reg) = init_repo(
        &[(
            "api_spec.json",
            r#"{"schema_version": 1, "currency": "USD"}"#,
        )],
        &[(
            "api_spec.json",
            r#"{"schema_version": 2, "currency": "EUR", "healthz_status": 200}"#,
        )],
    );
    let head_bad_health = add_branch_commit(
        repo_dir.path(),
        "feat/healthz-500",
        &base,
        &[(
            "api_spec.json",
            r#"{"schema_version": 2, "currency": "USD", "healthz_status": 500}"#,
        )],
        "healthz broken",
    );

    let req_dir = tempfile::tempdir().expect("req_dir");
    let req_file = req_dir.path().join("task.md");
    fs::write(
        &req_file,
        "# API Upgrade\n\n\
         - Update GET /profile to return schema_version 2 while preserving currency USD.\n\
         - Add brand-new GET /healthz returning HTTP 200.\n",
    )
    .expect("write");

    let provider = scripted(vec![
        oracle_rule(&[], &[], None, profile_and_healthz_draft()),
        empty_discovery_rule(),
        req_check_rule(&["REQ-1", "REQ-2"]),
    ]);
    let runner = WorkspaceFixtureRunner::new();
    let exec = || {
        execution_config(
            true,
            true,
            vec![HttpMethod::Get],
            vec!["/profile", "/healthz"],
        )
    };

    let store1 = tempfile::tempdir().expect("s1");
    let rep1 = run_oracle_review(RunOracleOpts {
        repo: repo_dir.path(),
        store: store_in(store1.path()),
        base: &base,
        head: &head_reg,
        fork: false,
        req_file: &req_file,
        execution: exec(),
        provider: provider.clone(),
        runner: runner.clone(),
        max_attempts: None,
        ci_imported: Vec::new(),
    });
    let req1_rt = runtime_of(&rep1, 0);
    assert_eq!(
        req1_rt.verdict,
        RequirementRuntimeVerdict::ConfirmedRegression
    );
    assert!(req1_rt.field_outcomes.iter().any(|f| {
        f.expectation_id == "exp-schema"
            && f.verdict == RequirementRuntimeVerdict::IntendedChangeMatched
    }));
    assert!(req1_rt.field_outcomes.iter().any(|f| {
        f.expectation_id == "exp-currency"
            && f.verdict == RequirementRuntimeVerdict::ConfirmedRegression
    }));
    assert_eq!(
        runtime_of(&rep1, 1).verdict,
        RequirementRuntimeVerdict::RequirementSatisfiedNoBaseline
    );

    let store2 = tempfile::tempdir().expect("s2");
    let rep2 = run_oracle_review(RunOracleOpts {
        repo: repo_dir.path(),
        store: store_in(store2.path()),
        base: &base,
        head: &head_bad_health,
        fork: false,
        req_file: &req_file,
        execution: exec(),
        provider,
        runner,
        max_attempts: None,
        ci_imported: Vec::new(),
    });
    assert_eq!(
        runtime_of(&rep2, 0).verdict,
        RequirementRuntimeVerdict::IntendedChangeMatched
    );
    assert_eq!(
        runtime_of(&rep2, 1).verdict,
        RequirementRuntimeVerdict::RequirementViolatedNoBaseline
    );
}

#[test]
fn disabled_fork_revoked_and_budget_exhausted_start_zero_runners_and_never_block() {
    let (repo_dir, base, head) = init_repo(
        &[("api_spec.json", r#"{"max_qty": 999}"#)],
        &[("api_spec.json", r#"{"max_qty": 10}"#)],
    );
    let req_dir = tempfile::tempdir().expect("req_dir");
    let excerpt = "Accept order quantities between 1 and 10 inclusive via POST /orders.";
    let req_file = req_dir.path().join("task.md");
    fs::write(&req_file, format!("# Task\n\n- {excerpt}\n")).expect("write");

    let cases = [
        (
            false,
            true,
            false,
            None,
            RequirementRuntimeVerdict::Skipped,
            "EXECUTION_DISABLED",
        ),
        (
            true,
            true,
            true,
            None,
            RequirementRuntimeVerdict::Skipped,
            "FORK_REFUSED",
        ),
        (
            true,
            false,
            false,
            None,
            RequirementRuntimeVerdict::Skipped,
            "PROFILE_REVOKED",
        ),
        (
            true,
            true,
            false,
            Some(0),
            RequirementRuntimeVerdict::Inconclusive,
            "BUDGET_EXHAUSTED",
        ),
    ];

    for (enabled, allowed, fork, max_attempts, want_verdict, want_code) in cases {
        let runner = WorkspaceFixtureRunner::new();
        let store_dir = tempfile::tempdir().expect("store");
        let rep = run_oracle_review(RunOracleOpts {
            repo: repo_dir.path(),
            store: store_in(store_dir.path()),
            base: &base,
            head: &head,
            fork,
            req_file: &req_file,
            execution: execution_config(enabled, allowed, vec![HttpMethod::Post], vec!["/orders"]),
            provider: scripted(vec![
                oracle_rule(&[], &[], None, qty_oracle_reply(excerpt, 10)),
                empty_discovery_rule(),
                req_check_rule(&["REQ-1"]),
            ]),
            runner: runner.clone(),
            max_attempts,
            ci_imported: Vec::new(),
        });

        assert_eq!(
            runner.calls(),
            0,
            "control case `{want_code}` must start 0 runner processes"
        );
        assert!(
            rep.review_result.blocked_by.is_empty(),
            "control case `{want_code}` must never mutate blocked_by"
        );
        let row = &rep
            .review_result
            .requirements_check
            .as_ref()
            .expect("req")
            .rows[0];
        let rt = row.runtime_check.as_ref().expect("rt");
        assert_eq!(rt.verdict, want_verdict, "verdict mismatch for {want_code}");
        assert_eq!(rt.gap_code.as_deref(), Some(want_code));
    }
}
