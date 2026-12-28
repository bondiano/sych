//! End-to-end integration tests for isolated Playwright browser verification (`#371`).
//!
//! Exercises ALL 5 acceptance criteria with real headless Chromium via `playwright-core` against
//! a self-contained loopback Axum checkout fixture:
//! 1. Identical API response on base & head where base shows confirmation and faulty head misses it.
//! 2. Corrected fixture passes repeatably with clean browser/server state; visual-only change,
//!    failed login, and unavailable browser cannot produce `ConfirmedRegression`.
//! 3. Unapproved origin, live off-origin redirect, unsupported action, excessive steps refused;
//!    disabled execution and fork reviews start zero browsers.
//! 4. Test credential redaction/omission across traces, screenshots, logs, reports, and public PR
//!    text, plus HTTP access control (`Caller` / `visible_run` / sandbox CSP) and 7-day retention.
//! 5. Validates the shipped `examples/personal/browser-checks.yaml` config and measures round latency.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use axum::Router;
use axum::routing::get;
use sych_adapters::execution::{BrowserRuntimeConfig, IsolatedRunner, execute_browser_check};
use sych_app::render;
use sych_core::runtime_decision::{InconclusiveReason, RuntimeVerdict};
use sych_core::typed_checks::{
    BrowserCheckPolicy, BrowserCheckSpec, BrowserStep, BrowserViewport, DEFAULT_BROWSER_LOCALE,
    DEFAULT_BROWSER_TIMEZONE, TypedCheckGapCode, TypedCheckSpec,
};
use sych_core::{Redactor, ReportView};
use tempfile::TempDir;
use tokio::net::TcpListener;

#[path = "browser_checks/credentials.rs"]
mod credentials;
#[path = "browser_checks/fixture.rs"]
mod fixture;

mod fake_github;
mod http;
mod world;

use fixture::{
    CheckoutAppState, CheckoutBrowserRunner, checkout_page, commit, git, run_browser_review,
    sample_browser_execution,
};

/// AC 1 & AC 5: Checkout fixture returns identical API JSON on base and head; base displays
/// confirmation while faulty head misses confirmation. Verifies `ConfirmedRegression`, failing
/// step, expected vs observed state, and measures round latency.
#[test]
fn checkout_fixture_exposes_missing_confirmation_with_identical_api_response() {
    let repo = TempDir::new().expect("repo");
    git(repo.path(), &["init", "-q", "-b", "main"]);
    let base = commit(repo.path(), "checkout_mode.txt", "ok\n", "base ok");
    let faulty = commit(
        repo.path(),
        "checkout_mode.txt",
        "missing_confirmation\n",
        "faulty head missing confirmation",
    );

    let started = Instant::now();
    let runner = CheckoutBrowserRunner::new(None);
    let report = run_browser_review(
        repo.path(),
        &base,
        &faulty,
        false,
        sample_browser_execution(true, true),
        Arc::clone(&runner) as Arc<dyn IsolatedRunner>,
    );
    let total_ms = started.elapsed().as_millis();
    let rounds = runner.calls.load(Ordering::SeqCst);
    eprintln!(
        "AC1 checkout regression: {rounds} rounds in {total_ms} ms ({} ms/round)",
        total_ms / u128::try_from(rounds.max(1)).expect("u128")
    );

    assert_eq!(report.runtime_decisions.len(), 1);
    let dec = &report.runtime_decisions[0];
    assert_eq!(dec.verdict, RuntimeVerdict::ConfirmedRegression);
    assert_eq!(dec.base_attempts, 2);
    assert_eq!(dec.head_attempts, 2);

    let md = render::markdown(
        &report,
        &ReportView::from_result(&report.review_result, report.snapshot.as_ref()),
    );
    assert!(
        md.contains("CONFIRMED_REGRESSION"),
        "markdown must state CONFIRMED_REGRESSION:\n{md}"
    );
    assert!(
        md.contains("first divergent browser assertion"),
        "markdown must identify first divergent browser assertion:\n{md}"
    );
    assert!(
        md.contains("wait_visible (#confirmation)"),
        "markdown must name the failing step:\n{md}"
    );
    assert!(
        md.contains("expected:") && md.contains("observed:"),
        "markdown must show expected vs observed state:\n{md}"
    );
}

/// AC 2a: Corrected fixture passes repeatably with clean browser storage & server state;
/// visual-only CSS change yields `StableChangeNoRegression` + review question, never
/// `ConfirmedRegression`.
#[test]
fn corrected_fixture_and_visual_only_diff() {
    let repo = TempDir::new().expect("repo");
    git(repo.path(), &["init", "-q", "-b", "main"]);
    let base = commit(repo.path(), "checkout_mode.txt", "ok\n", "base ok");
    let fixed = commit(repo.path(), "checkout_mode.txt", "ok\n", "corrected head");
    let visual = commit(
        repo.path(),
        "checkout_mode.txt",
        "visual_only\n",
        "visual css change only",
    );

    let mut clean_exec = sample_browser_execution(true, true);
    if let Some(TypedCheckSpec::Browser(spec)) = clean_exec
        .profiles
        .get_mut("checkout-browser")
        .and_then(|p| p.typed_checks.as_mut())
        .and_then(|t| t.checks.first_mut())
    {
        spec.steps.insert(
            1,
            BrowserStep::AssertText {
                selector: "#storage-check".into(),
                expected: "CLEAN_STORAGE".into(),
                exact: true,
            },
        );
        spec.steps.push(BrowserStep::AssertText {
            selector: "#confirmation".into(),
            expected: "Order confirmed: ord-1 (express)".into(),
            exact: true,
        });
    }

    let ok_started = Instant::now();
    let ok_runner = CheckoutBrowserRunner::new(None);
    let ok_rep = run_browser_review(
        repo.path(),
        &base,
        &fixed,
        false,
        clean_exec,
        Arc::clone(&ok_runner) as Arc<dyn IsolatedRunner>,
    );
    let ok_ms = ok_started.elapsed().as_millis();
    let ok_rounds = ok_runner.calls.load(Ordering::SeqCst);
    eprintln!(
        "AC2 passing checkout: {ok_rounds} rounds in {ok_ms} ms ({} ms/round)",
        ok_ms / u128::try_from(ok_rounds.max(1)).expect("u128")
    );
    assert_eq!(ok_rep.runtime_decisions.len(), 1);
    assert_eq!(
        ok_rep.runtime_decisions[0].verdict,
        RuntimeVerdict::StableEqual
    );
    assert_eq!(ok_rep.runtime_decisions[0].base_attempts, 2);
    assert_eq!(ok_rep.runtime_decisions[0].head_attempts, 1);

    let vis_runner = CheckoutBrowserRunner::new(None);
    let vis_rep = run_browser_review(
        repo.path(),
        &base,
        &visual,
        false,
        sample_browser_execution(true, true),
        Arc::clone(&vis_runner) as Arc<dyn IsolatedRunner>,
    );
    assert_eq!(vis_rep.runtime_decisions.len(), 1);
    assert_eq!(
        vis_rep.runtime_decisions[0].verdict,
        RuntimeVerdict::StableChangeNoRegression,
        "visual-only diff must never create ConfirmedRegression: {:?}",
        vis_rep.runtime_decisions[0]
    );
    let vis_md = render::markdown(
        &vis_rep,
        &ReportView::from_result(&vis_rep.review_result, vis_rep.snapshot.as_ref()),
    );
    assert!(
        vis_md.contains("review question") && vis_md.contains("visual-only"),
        "visual-only diff must render as a review question:\n{vis_md}"
    );
}

/// AC 2b: Failed login and unavailable browser NEVER produce `ConfirmedRegression`.
#[test]
fn failed_login_and_unavailable_browser_never_confirm_regression() {
    let login_repo = TempDir::new().expect("login repo");
    git(login_repo.path(), &["init", "-q", "-b", "main"]);
    let login_base = commit(
        login_repo.path(),
        "checkout_mode.txt",
        "login_failed\n",
        "login fail base",
    );
    let login_head = commit(
        login_repo.path(),
        "checkout_mode.txt",
        "login_failed\n",
        "login fail head",
    );
    let login_rep = run_browser_review(
        login_repo.path(),
        &login_base,
        &login_head,
        false,
        sample_browser_execution(true, true),
        CheckoutBrowserRunner::new(None) as Arc<dyn IsolatedRunner>,
    );
    assert_eq!(login_rep.runtime_decisions.len(), 1);
    assert_eq!(
        login_rep.runtime_decisions[0].verdict,
        RuntimeVerdict::PreExistingFailure
    );

    let unavail_runner =
        CheckoutBrowserRunner::new(Some(PathBuf::from("/nonexistent/chrome-headless-shell")));
    let unavail_rep = run_browser_review(
        login_repo.path(),
        &login_base,
        &login_head,
        false,
        sample_browser_execution(true, true),
        unavail_runner as Arc<dyn IsolatedRunner>,
    );
    assert_eq!(unavail_rep.runtime_decisions.len(), 1);
    assert_eq!(
        unavail_rep.runtime_decisions[0].verdict,
        RuntimeVerdict::Inconclusive {
            reason: InconclusiveReason::InfrastructureFailure
        }
    );
}

/// AC 3a: Unapproved origin, unsupported action, and excessive steps are refused; disabled
/// execution and fork reviews start zero browsers.
#[test]
fn refusals_for_disabled_fork_unapproved_origin_and_excessive_steps() {
    let repo = TempDir::new().expect("repo");
    git(repo.path(), &["init", "-q", "-b", "main"]);
    let base = commit(repo.path(), "checkout_mode.txt", "ok\n", "base");
    let head = commit(repo.path(), "checkout_mode.txt", "ok\n", "head");

    for (fork, enabled, allowed) in [
        (true, true, true),
        (false, false, true),
        (false, true, false),
    ] {
        let runner = CheckoutBrowserRunner::new(None);
        let _ = run_browser_review(
            repo.path(),
            &base,
            &head,
            fork,
            sample_browser_execution(enabled, allowed),
            Arc::clone(&runner) as Arc<dyn IsolatedRunner>,
        );
        assert_eq!(
            runner.calls.load(Ordering::SeqCst),
            0,
            "fork={fork} enabled={enabled} allowed={allowed} must start zero browsers"
        );
    }

    let mut bad_exec = sample_browser_execution(true, true);
    let typed = bad_exec
        .profiles
        .get_mut("checkout-browser")
        .expect("profile")
        .typed_checks
        .as_mut()
        .expect("typed");
    typed.browser.as_mut().expect("browser").max_steps = 2;
    typed.checks = vec![TypedCheckSpec::Browser(BrowserCheckSpec {
        id: "rogue_browser".into(),
        origin: Some("https://evil.example".into()),
        steps: vec![
            BrowserStep::Navigate {
                path: "/checkout".into(),
                query: BTreeMap::new(),
            },
            BrowserStep::Click {
                selector: "#a".into(),
            },
            BrowserStep::Click {
                selector: "#b".into(),
            },
        ],
    })];
    let bad_runner = CheckoutBrowserRunner::new(None);
    let bad_rep = run_browser_review(
        repo.path(),
        &base,
        &head,
        false,
        bad_exec,
        Arc::clone(&bad_runner) as Arc<dyn IsolatedRunner>,
    );
    assert_eq!(bad_runner.calls.load(Ordering::SeqCst), 0);
    assert!(
        bad_rep
            .review_result
            .unresolved_questions
            .iter()
            .any(|q| q.contains("TYPED_CHECK_REFUSED")),
        "{:?}",
        bad_rep.review_result.unresolved_questions
    );

    let eval_step = r#"{"action":"evaluate","expression":"document.cookie"}"#;
    assert!(serde_json::from_str::<BrowserStep>(eval_step).is_err());
}

/// AC 3b: Live off-origin redirect is blocked in Playwright and emits `OffOriginRedirect`.
#[tokio::test(flavor = "current_thread")]
async fn live_off_origin_redirect_is_refused() {
    let state = CheckoutAppState {
        mode: "redirect_external".into(),
        order_seq: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/checkout", get(checkout_page))
        .with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let origin = format!("http://{addr}");
    let policy = BrowserCheckPolicy {
        allowed_origins: vec!["http://127.0.0.1".into()],
        allowed_path_prefixes: vec!["/checkout".into()],
        viewport: BrowserViewport::default(),
        locale: DEFAULT_BROWSER_LOCALE.into(),
        timezone: DEFAULT_BROWSER_TIMEZONE.into(),
        max_steps: 5,
        timeout_ms: 10_000,
        max_output_bytes: 32_768,
        max_artifact_bytes: 1_048_576,
        capture_screenshots: true,
        capture_trace: false,
        mask_selectors: Vec::new(),
    };
    let spec = BrowserCheckSpec {
        id: "redirect_check".into(),
        origin: None,
        steps: vec![BrowserStep::Navigate {
            path: "/checkout".into(),
            query: BTreeMap::new(),
        }],
    };
    let redirect_gap = execute_browser_check(
        &spec,
        &policy,
        BrowserRuntimeConfig {
            origin: Some(&origin),
            ..Default::default()
        },
        Redactor::builtin(),
    )
    .await
    .expect_err("off-origin redirect must be refused");
    server.abort();
    assert_eq!(
        redirect_gap.code,
        TypedCheckGapCode::OffOriginRedirect,
        "{redirect_gap:?}"
    );
}
