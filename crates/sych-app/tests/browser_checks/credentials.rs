//! AC 4 tests: credential redaction, artifact omission, HTTP access control, and 7-day retention.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::{get, post};
use sych_adapters::execution::{
    BrowserCheckExecution, BrowserRuntimeConfig, execute_browser_check,
};
use sych_core::api::RunRuntime;
use sych_core::publication::{SummaryContext, render_summary};
use sych_core::runtime_obs::{
    ComparisonGap, ComparisonGapCode, ObservationComparison, ObservationComparisonStatus,
    RuntimeArtifactKind, RuntimeArtifactStatus,
};
use sych_core::typed_checks::{
    BrowserCheckPolicy, BrowserCheckSpec, BrowserElementState, BrowserStep, BrowserViewport,
    DEFAULT_BROWSER_LOCALE, DEFAULT_BROWSER_TIMEZONE,
};
use sych_core::{Redactor, RunFacts, RunId, SchemaVersion, SourceSide, Timestamp};
use sych_storage::{ArtifactKind, TENANT_LOCAL};
use tokio::net::TcpListener;

use crate::fixture::{CheckoutAppState, api_checkout, checkout_page};
use crate::http::listen;
use crate::world::{commit_result, world};

const CANARY_PASS: &str = "TestPass-Canary-98765!";
const CANARY_TOKEN: &str = "ghp_canarytoken1234567890abcdef123456";

async fn run_credential_fixture(mode: &str) -> BrowserCheckExecution {
    let state = CheckoutAppState {
        mode: mode.to_owned(),
        order_seq: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/checkout", get(checkout_page))
        .route("/api/checkout", post(api_checkout))
        .with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let policy = BrowserCheckPolicy {
        allowed_origins: vec!["http://127.0.0.1".into()],
        allowed_path_prefixes: vec!["/checkout".into()],
        viewport: BrowserViewport::default(),
        locale: DEFAULT_BROWSER_LOCALE.into(),
        timezone: DEFAULT_BROWSER_TIMEZONE.into(),
        max_steps: 12,
        timeout_ms: 15_000,
        max_output_bytes: 32_768,
        max_artifact_bytes: 2 * 1024 * 1024,
        capture_screenshots: true,
        capture_trace: true,
        mask_selectors: Vec::new(),
    };
    let spec = BrowserCheckSpec {
        id: "credential_flow".into(),
        origin: None,
        steps: vec![
            BrowserStep::Navigate {
                path: "/checkout".into(),
                query: BTreeMap::new(),
            },
            BrowserStep::Fill {
                selector: "#customer-email".into(),
                value: "buyer@fixture.local".into(),
                sensitive: false,
            },
            BrowserStep::Fill {
                selector: "#password".into(),
                value: CANARY_PASS.into(),
                sensitive: true,
            },
            BrowserStep::Click {
                selector: "#submit-order".into(),
            },
            BrowserStep::WaitVisible {
                selector: "#confirmation".into(),
                timeout_ms: Some(3000),
            },
            BrowserStep::AssertState {
                selector: "#confirmation".into(),
                expected: BrowserElementState::Visible,
            },
            BrowserStep::Screenshot {
                name: "after_login".into(),
            },
        ],
    };
    let origin = format!("http://{addr}");
    let out = execute_browser_check(
        &spec,
        &policy,
        BrowserRuntimeConfig {
            origin: Some(&origin),
            side: Some(SourceSide::Head),
            round: Some(1),
            ..Default::default()
        },
        Redactor::builtin(),
    )
    .await
    .expect("credential fixture executes");
    server.abort();
    out
}

/// AC 4a: Test credentials are redacted or omitted in traces, screenshots, logs, and observations.
#[tokio::test(flavor = "current_thread")]
async fn credential_redaction_and_unredactable_artifact_omission() {
    let masked_exec = run_credential_fixture("ok").await;
    let unredactable_exec = run_credential_fixture("leak_unmasked_credential").await;

    let trace_meta = masked_exec
        .artifacts_meta
        .iter()
        .find(|a| a.kind == RuntimeArtifactKind::Trace)
        .expect("trace metadata present");
    assert_eq!(trace_meta.status, RuntimeArtifactStatus::Omitted);
    assert!(
        trace_meta
            .omitted_reason
            .as_deref()
            .is_some_and(|r| r.contains("OMITTED_UNREDACTABLE_TRACE")),
        "{trace_meta:?}"
    );

    let shot_meta = masked_exec
        .artifacts_meta
        .iter()
        .find(|a| a.kind == RuntimeArtifactKind::Screenshot)
        .expect("screenshot metadata");
    assert_eq!(shot_meta.status, RuntimeArtifactStatus::Stored);
    assert!(shot_meta.redacted);

    let log_cap = masked_exec
        .captured_artifacts
        .iter()
        .find(|a| a.kind == RuntimeArtifactKind::ConsoleLog)
        .expect("console log captured");
    let log_text = String::from_utf8_lossy(&log_cap.bytes);
    assert!(
        !log_text.contains(CANARY_PASS) && !log_text.contains(CANARY_TOKEN),
        "credential leaked into console log: {log_text}"
    );
    assert!(log_text.contains("[REDACTED]"), "{log_text}");

    let obs_json = serde_json::to_string(&masked_exec.observation).expect("json");
    assert!(!obs_json.contains(CANARY_PASS) && !obs_json.contains(CANARY_TOKEN));

    let leaked_shot = unredactable_exec
        .artifacts_meta
        .iter()
        .find(|a| a.kind == RuntimeArtifactKind::Screenshot)
        .expect("unredactable screenshot metadata");
    assert_eq!(leaked_shot.status, RuntimeArtifactStatus::Omitted);
    assert!(
        leaked_shot
            .omitted_reason
            .as_deref()
            .is_some_and(|r| r.contains("OMITTED_UNREDACTABLE_SCREENSHOT")),
        "{leaked_shot:?}"
    );
    assert!(
        !unredactable_exec
            .captured_artifacts
            .iter()
            .any(|a| a.kind == RuntimeArtifactKind::Screenshot)
    );
}

async fn assert_artifact_http_access(art_url: &str, expected_bytes: &[u8]) {
    let client = reqwest::Client::new();
    assert_eq!(
        client.get(art_url).send().await.expect("unauth").status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(art_url)
            .bearer_auth("outsider-token-0123456789")
            .send()
            .await
            .expect("outsider")
            .status(),
        StatusCode::NOT_FOUND
    );

    let ok = client
        .get(art_url)
        .bearer_auth("reader-token-0123456789")
        .send()
        .await
        .expect("reader");
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(
        ok.headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok()),
        Some("default-src 'none'; sandbox")
    );
    assert_eq!(
        ok.headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        ok.bytes().await.expect("png bytes").as_ref(),
        expected_bytes
    );
}

async fn assert_runtime_http_access(
    runtime_url: &str,
    run_id_str: &str,
    artifact_id: &str,
    size_bytes: u64,
) {
    let client = reqwest::Client::new();
    assert_eq!(
        client
            .get(runtime_url)
            .send()
            .await
            .expect("unauth runtime")
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(runtime_url)
            .bearer_auth("outsider-token-0123456789")
            .send()
            .await
            .expect("outsider runtime")
            .status(),
        StatusCode::NOT_FOUND
    );
    let runtime_ok: RunRuntime = client
        .get(runtime_url)
        .bearer_auth("reader-token-0123456789")
        .send()
        .await
        .expect("reader runtime")
        .error_for_status()
        .expect("runtime 200")
        .json()
        .await
        .expect("runtime json");
    assert_eq!(runtime_ok.run_id, run_id_str);
    assert!(runtime_ok.facts_available);
    assert_eq!(runtime_ok.comparisons.len(), 1);
    assert_eq!(
        runtime_ok.comparisons[0].status,
        ObservationComparisonStatus::Incomplete
    );
    assert_eq!(runtime_ok.browser_artifacts.len(), 1);
    assert_eq!(runtime_ok.browser_artifacts[0].artifact_id, artifact_id);
    assert_eq!(runtime_ok.browser_artifacts[0].content_type, "image/png");
    assert_eq!(runtime_ok.browser_artifacts[0].size_bytes, size_bytes);
    assert!(runtime_ok.browser_artifacts[0].available);
}

fn sample_runtime_facts() -> RunFacts {
    RunFacts {
        runtime_comparisons: vec![ObservationComparison {
            schema_version: SchemaVersion,
            status: ObservationComparisonStatus::Incomplete,
            base_identity: None,
            head_identity: None,
            base_evidence_id: None,
            head_evidence_id: None,
            diffs: Vec::new(),
            gaps: vec![ComparisonGap {
                code: ComparisonGapCode::MissingBase,
                observation_id: None,
                detail: "base fixture not run".into(),
            }],
            truncated: false,
            truncation_notes: Vec::new(),
        }],
        ..RunFacts::default()
    }
}

/// AC 4b: Stored browser artifacts enforce HTTP access control, sandbox CSP, PR text safety, and
/// 7-day retention GC.
#[tokio::test(flavor = "current_thread")]
async fn stored_browser_artifact_enforces_access_control_csp_and_retention() {
    let masked_exec = run_credential_fixture("ok").await;
    let shot_cap = masked_exec
        .captured_artifacts
        .iter()
        .find(|a| a.kind == RuntimeArtifactKind::Screenshot)
        .expect("captured png");
    let artifact_id = shot_cap
        .storage_role
        .strip_prefix("browser_artifact/")
        .expect("role prefix");

    let w = world(None).await;
    let head_sha = commit_result(&w, 0).await;
    let url = listen(&w).await;
    let run_id_str = w.run_ids().await[0].clone();
    let run_id = RunId(run_id_str.parse().expect("uuid"));
    let result = w.result(0).await;
    let run_handle = w
        .app
        .storage
        .run_handle(TENANT_LOCAL, run_id)
        .await
        .expect("run handle");
    let now = (w.app.now)();
    w.app
        .storage
        .put_raw_artifact(
            &run_handle,
            &shot_cap.storage_role,
            ArtifactKind::BrowserArtifact,
            &shot_cap.bytes,
            now,
        )
        .await
        .expect("put browser png");
    let facts = sample_runtime_facts();
    w.app
        .storage
        .put_artifact(&run_handle, "facts", ArtifactKind::Facts, &facts, now)
        .await
        .expect("put facts");

    let pr_text = render_summary(
        &result,
        &[],
        &SummaryContext {
            marker: "sych:test",
            repo: Some("o/r"),
            head_sha: &head_sha,
            base_sha: &w.base,
            result_url: None,
            duration_seconds: Some(1),
            earlier: &[],
        },
    );
    assert!(!pr_text.contains(CANARY_PASS) && !pr_text.contains(CANARY_TOKEN));

    let art_url = format!("{url}/v1/runs/{run_id_str}/browser-artifacts/{artifact_id}");
    assert_artifact_http_access(&art_url, &shot_cap.bytes).await;

    let runtime_url = format!("{url}/v1/runs/{run_id_str}/runtime");
    assert_runtime_http_access(
        &runtime_url,
        &run_id_str,
        artifact_id,
        shot_cap.bytes.len() as u64,
    )
    .await;

    while w.engine.publish_once().await.expect("publish") {}
    let expired = Timestamp::from_second(now.as_second() + 8 * 86_400).expect("ts");
    let pruned = w.app.storage.prune(expired, false).await.expect("prune");
    assert!(
        pruned
            .candidates
            .iter()
            .any(|c| c.kind == "browser_artifact"),
        "{pruned:?}"
    );
    let client = reqwest::Client::new();
    let runtime_after: RunRuntime = client
        .get(&runtime_url)
        .bearer_auth("reader-token-0123456789")
        .send()
        .await
        .expect("reader runtime after prune")
        .error_for_status()
        .expect("runtime 200 after prune")
        .json()
        .await
        .expect("runtime json after prune");
    assert_eq!(runtime_after.browser_artifacts.len(), 1);
    assert!(!runtime_after.browser_artifacts[0].available);

    let gone = client
        .get(&art_url)
        .bearer_auth("reader-token-0123456789")
        .send()
        .await
        .expect("after prune");
    assert_eq!(gone.status(), StatusCode::CONFLICT);
}
