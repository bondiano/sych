//! End-to-end server command (`/sych keep <N|finding_id>`) and `/v1` HTTP API tests for kept
//! regression checks (`#362`): authorization, deduplication, stale-numbering refusal, static-only
//! refusal, stable finding-UUID lookup after a fix, idempotency, retirement, and isolation.

use reqwest::StatusCode;
use serde_json::{Value, json};
use sych_core::invariants::{
    FocusedTestSpec, InvariantDomain, InvariantLink, InvariantVerificationKind,
};
use sych_core::kept_checks::KeptCheckState;
use sych_core::runtime_decision::{ExpectationViolation, RuntimeDecision, RuntimeVerdict};
use sych_core::runtime_obs::ObservationIdentity;
use sych_core::{
    EvidenceId, FindingId, GitHashAlgorithm, GitObjectId, KeptCheckId, RunFacts, SchemaVersion,
    SourceSide, Support, sha256,
};
use sych_storage::Visibility;

mod fake_github;
mod http;
mod world;

use fake_github::lock;
use http::{call, listen};
use world::{commit_claimed_with_facts, world_server};

const EXECUTION_YAML: &str = "\nexecution:\n  enabled: true\n  allowed_profiles: [idempotency-obs]\n  profiles:\n    idempotency-obs:\n      image: alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc\n      executable: /bin/sh\n      args:\n        - scripts/observe.sh\n      timeout_seconds: 60\n      report: runtime_observation\n      compare_base: true\n      structured_observations: true\n      seed: seed-v1\n      expectations:\n        - kind: event_count_equals\n          observation_id: payment\n          event_name: charge_created\n          expected_count: 1\n";

fn confirmed_facts(ev_id: EvidenceId) -> RunFacts {
    let mut facts = RunFacts::default();
    facts.runtime_decisions.push(RuntimeDecision {
        schema_version: SchemaVersion,
        verdict: RuntimeVerdict::ConfirmedRegression,
        stopping_reason: "base passed cleanly; head failed 2 consecutive rounds".into(),
        base_attempts: 1,
        head_attempts: 2,
        total_elapsed_ms: 42,
        compared_fields: vec!["payment.events".into()],
        violated_expectations: vec![ExpectationViolation {
            observation_id: "payment".into(),
            description: "expected 1 charge_created event".into(),
            actual: "2".into(),
        }],
        comparison: None,
        masked_fields: Vec::new(),
        evidence_ids: vec![ev_id],
        base_identity: Some(ObservationIdentity {
            profile_name: "idempotency-obs".into(),
            runner_image_digest:
                "alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc"
                    .into(),
            commit_oid: GitObjectId::new(
                GitHashAlgorithm::Sha1,
                "1111111111111111111111111111111111111111",
            )
            .expect("base oid"),
            side: SourceSide::DiffBase,
            scenario_id: "dup_payment_webhook".into(),
            input_digest: sha256(b"in"),
            environment_digest: sha256(b"env"),
            seed: Some("seed-v1".into()),
        }),
        head_identity: Some(ObservationIdentity {
            profile_name: "idempotency-obs".into(),
            runner_image_digest:
                "alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc"
                    .into(),
            commit_oid: GitObjectId::new(
                GitHashAlgorithm::Sha1,
                "2222222222222222222222222222222222222222",
            )
            .expect("head oid"),
            side: SourceSide::Head,
            scenario_id: "dup_payment_webhook".into(),
            input_digest: sha256(b"in"),
            environment_digest: sha256(b"env"),
            seed: Some("seed-v1".into()),
        }),
    });
    facts
}

async fn seed_two_findings(w: &world::World) -> (String, FindingId, FindingId) {
    let head = w.branch("src/b.rs");
    w.open_pull(&head, &w.base, false);
    w.pr_event("d-1", "opened", &head).await;
    w.schedule(6).await;

    let ev_id = EvidenceId::new_v7();
    let facts = confirmed_facts(ev_id);
    let mut eligible_id = FindingId::new_v7();
    let mut static_id = FindingId::new_v7();
    commit_claimed_with_facts(w, &head, 2, b"policy", Some(&facts), |res| {
        let anchors = res.findings[0].anchors.clone();
        // Finding 0: eligible confirmed ExecutedRegression.
        res.findings[0].id = eligible_id;
        res.findings[0].title = "Duplicate webhook creates two charges".into();
        res.findings[0].support = Support::ExecutedCounterexample;
        res.findings[0].evidence_ids = vec![ev_id];
        res.findings[0].invariant = Some(InvariantLink {
            domain: InvariantDomain::Idempotency,
            invariant_statement: "duplicate payment webhook creates one charge".into(),
            invariant_sources: Vec::new(),
            affected_changes: anchors,
            observable_mismatch: "2 charge_created events vs 1".into(),
            verification_kind: InvariantVerificationKind::ExecutedRegression,
            existing_tests: vec!["test_duplicate_webhook".into()],
            focused_test: Some(FocusedTestSpec {
                name: "dup_payment_webhook".into(),
                domain: InvariantDomain::Idempotency,
                invariant_statement: "duplicate payment webhook creates one charge".into(),
                setup: "seed pending order".into(),
                action: "deliver payment.succeeded twice".into(),
                expected_events: vec!["charge_created".into()],
                target_tests: vec!["test_duplicate_webhook".into()],
            }),
        });
        // Finding 1: static-only finding (must be refused by /sych keep and /v1).
        static_id = res.findings[1].id;
        res.findings[1].title = "Static-only suspicion".into();
        res.findings[1].support = Support::StaticTrace;
        res.findings[1].invariant = None;
        eligible_id = res.findings[0].id;
    })
    .await;
    while w.engine.publish_once().await.expect("publish") {}
    (head, eligible_id, static_id)
}

async fn assert_keep_command_refusals(
    w: &world::World,
    vis: Visibility<'_>,
    repo_id: i64,
    eligible_idx: u32,
    static_idx: u32,
) {
    // 1. Unauthorized user (write permission only) -> refused.
    lock(&w.fake)
        .permissions
        .insert("dev".into(), "write".into());
    lock(&w.fake)
        .permissions
        .insert("lead".into(), "maintain".into());
    w.comment("d-auth", "dev", &format!("/sych keep {eligible_idx}"))
        .await;
    w.schedule(1).await;
    assert_eq!(
        w.app
            .storage
            .list_kept_checks(vis, repo_id, None)
            .await
            .expect("list"),
        Vec::new()
    );
    assert!(
        w.events()
            .await
            .contains(&"SKIPPED:UNAUTHORIZED_COMMAND".to_owned())
    );

    // 2. Maintainer targeting static-only finding -> KEEP_REFUSED.
    w.comment("d-static", "lead", &format!("/sych keep {static_idx}"))
        .await;
    w.schedule(1).await;
    assert_eq!(
        w.app
            .storage
            .list_kept_checks(vis, repo_id, None)
            .await
            .expect("list"),
        Vec::new()
    );
    assert!(w.events().await.contains(&"KEEP_REFUSED".to_owned()));

    // 3. Comment created before summary finished_at -> ambiguous numbering refused.
    let old_comment = json!({
        "action": "created",
        "sender": {"login": "lead"},
        "installation": {"id": 9},
        "repository": {"id": 42, "full_name": "o/r"},
        "issue": {"number": 7, "pull_request": {}},
        "comment": {
            "id": 901,
            "created_at": "2020-01-01T00:00:00Z",
            "body": format!("/sych keep {eligible_idx}")
        }
    });
    w.deliver("d-old-ts", "issue_comment", &old_comment).await;
    w.schedule(1).await;
    assert_eq!(
        w.app
            .storage
            .list_kept_checks(vis, repo_id, None)
            .await
            .expect("list"),
        Vec::new()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn keep_command_authorization_dedup_stale_numbering_static_refusal_and_uuid_after_fix() {
    let w = world_server(None, None, EXECUTION_YAML).await;
    let (_head, eligible_id, _static_id) = seed_two_findings(&w).await;
    let repo_id = w.app.storage.repositories("local").await.expect("repos")[0].id;
    let vis = Visibility {
        tenant_id: "local",
        repositories: None,
    };

    let delivered = w
        .app
        .storage
        .delivered_summary_state(1)
        .await
        .expect("summary")
        .expect("delivered");
    let items = delivered.summary_items.as_deref().expect("summary items");
    assert_eq!(items.len(), 2);
    let eligible_idx = items
        .iter()
        .find(|i| i.finding_id == eligible_id)
        .expect("eligible item")
        .index;
    let static_idx = items
        .iter()
        .find(|i| i.finding_id != eligible_id)
        .expect("static item")
        .index;

    assert_keep_command_refusals(&w, vis, repo_id, eligible_idx, static_idx).await;

    // 4. Maintainer targeting eligible finding on fresh summary -> KEPT_CHECK_SAVED.
    w.comment("d-keep-1", "lead", &format!("/sych keep {eligible_idx}"))
        .await;
    w.schedule(1).await;
    let checks = w
        .app
        .storage
        .list_kept_checks(vis, repo_id, Some(KeptCheckState::Active))
        .await
        .expect("list");
    assert_eq!(checks.len(), 1);
    let saved_id = checks[0].check_id;
    assert_eq!(checks[0].source_finding_id, eligible_id);
    assert_eq!(checks[0].source_change_number, Some(7));
    assert_eq!(checks[0].profile_name, "idempotency-obs");
    assert!(w.events().await.contains(&"KEPT_CHECK_SAVED".to_owned()));

    // 5. Repeating /sych keep N deduplicates to the exact same active check.
    w.comment("d-keep-dup", "lead", &format!("/sych keep {eligible_idx}"))
        .await;
    w.schedule(1).await;
    let checks_after_dup = w
        .app
        .storage
        .list_kept_checks(vis, repo_id, Some(KeptCheckState::Active))
        .await
        .expect("list");
    assert_eq!(checks_after_dup.len(), 1);
    assert_eq!(checks_after_dup[0].check_id, saved_id);
    assert!(
        w.events()
            .await
            .contains(&"KEPT_CHECK_DEDUPLICATED".to_owned())
    );

    assert_stale_numbering_and_uuid_after_fix(
        &w,
        vis,
        repo_id,
        eligible_idx,
        eligible_id,
        saved_id,
    )
    .await;
}

async fn assert_stale_numbering_and_uuid_after_fix(
    w: &world::World,
    vis: Visibility<'_>,
    repo_id: i64,
    eligible_idx: u32,
    eligible_id: FindingId,
    saved_id: KeptCheckId,
) {
    // 6. Push a newer revision (fix) so the old summary numbering becomes stale.
    world::git(&w.origin, &["checkout", "-q", "-B", "pr", &w.base]);
    let head2 = world::commit(&w.origin, "src/b.rs", "pub fn b() { let _ = 2; }\n");
    world::git(&w.origin, &["checkout", "-q", "main"]);
    w.open_pull(&head2, &w.base, false);
    w.pr_event("d-sync", "synchronize", &head2).await;
    w.schedule(6).await;
    let refused_before = w
        .events()
        .await
        .iter()
        .filter(|e| e.as_str() == "KEEP_REFUSED")
        .count();
    w.comment("d-stale", "lead", &format!("/sych keep {eligible_idx}"))
        .await;
    w.schedule(1).await;
    let refused_after = w
        .events()
        .await
        .iter()
        .filter(|e| e.as_str() == "KEEP_REFUSED")
        .count();
    assert!(
        refused_after > refused_before,
        "stale summary numbering must be refused"
    );

    // 7. Complete & publish the clean fix (0 defects), retire the check, then keep by stable UUID.
    commit_claimed_with_facts(w, &head2, 0, b"policy", None, |_| {}).await;
    while w.engine.publish_once().await.expect("publish fix") {}
    w.app
        .storage
        .retire_kept_check(vis, saved_id, "lead", "reset", world::now())
        .await
        .expect("retire");
    w.comment("d-uuid", "lead", &format!("/sych keep {eligible_id}"))
        .await;
    w.schedule(1).await;
    let active_after_uuid = w
        .app
        .storage
        .list_kept_checks(vis, repo_id, Some(KeptCheckState::Active))
        .await
        .expect("list");
    assert_eq!(
        active_after_uuid.len(),
        1,
        "stable finding UUID must work even after a fix removed it from the latest summary"
    );
    assert_eq!(active_after_uuid[0].source_finding_id, eligible_id);
    assert_ne!(active_after_uuid[0].check_id, saved_id);
}

async fn assert_http_auth_and_static_refusal(
    url: &str,
    list_path: &str,
    run_id: &str,
    eligible_id: FindingId,
    static_id: FindingId,
) {
    assert_eq!(
        call(url, "GET", list_path, None, None, &Value::Null)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(url, "GET", list_path, Some("outsider"), None, &Value::Null)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let create_body = json!({"run_id": run_id, "finding_id": eligible_id});
    assert_eq!(
        call(
            url,
            "POST",
            list_path,
            Some("writer"),
            Some("k0"),
            &create_body
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(url, "POST", list_path, Some("lead"), None, &create_body)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(
            url,
            "POST",
            list_path,
            Some("outsider"),
            Some("k1"),
            &create_body
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            url,
            "POST",
            "/v1/repositories/99999/kept-checks",
            Some("lead"),
            Some("k1-missing"),
            &create_body,
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let static_body = json!({"run_id": run_id, "finding_id": static_id});
    let (st_static, err_static) = call(
        url,
        "POST",
        list_path,
        Some("lead"),
        Some("k-static"),
        &static_body,
    )
    .await;
    assert_eq!(st_static, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err_static["error"]["code"], "KEEP_REFUSED");
}

async fn assert_http_retire_lifecycle(url: &str, list_path: &str, check_id: &str) {
    let retire_path = format!("/v1/kept-checks/{check_id}/retire");
    let retire_body = json!({"reason": "behavior intentionally changed"});
    assert_eq!(
        call(
            url,
            "POST",
            &retire_path,
            Some("writer"),
            Some("r0"),
            &retire_body
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            url,
            "POST",
            &retire_path,
            Some("outsider"),
            Some("r1"),
            &retire_body
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            url,
            "POST",
            "/v1/kept-checks/01900000-0000-7000-8000-000000000000/retire",
            Some("lead"),
            Some("r1-missing"),
            &retire_body,
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let (st_r1, body_r1) = call(
        url,
        "POST",
        &retire_path,
        Some("lead"),
        Some("r2"),
        &retire_body,
    )
    .await;
    assert_eq!(st_r1, StatusCode::OK);
    assert_eq!(body_r1["state"], "RETIRED");
    assert_eq!(body_r1["already_retired"], false);

    let (st_r2, body_r2) = call(
        url,
        "POST",
        &retire_path,
        Some("lead"),
        Some("r3"),
        &retire_body,
    )
    .await;
    assert_eq!(st_r2, StatusCode::OK);
    assert_eq!(body_r2["state"], "RETIRED");
    assert_eq!(body_r2["already_retired"], true);

    let (_, active_now) = call(
        url,
        "GET",
        &format!("{list_path}?state=ACTIVE"),
        Some("lead"),
        None,
        &Value::Null,
    )
    .await;
    assert_eq!(
        active_now["items"].as_array().expect("items").as_slice(),
        &[] as &[Value]
    );
    let (_, retired_now) = call(
        url,
        "GET",
        &format!("{list_path}?state=RETIRED"),
        Some("lead"),
        None,
        &Value::Null,
    )
    .await;
    assert_eq!(retired_now["items"].as_array().expect("items").len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn kept_checks_http_api_auth_idempotency_retire_and_tenant_isolation() {
    let w = world_server(None, None, EXECUTION_YAML).await;
    let (_head, eligible_id, static_id) = seed_two_findings(&w).await;
    let repo_id = w.app.storage.repositories("local").await.expect("repos")[0].id;
    let run_id = w.run_ids().await[0].clone();
    let url = listen(&w).await;
    let list_path = format!("/v1/repositories/{repo_id}/kept-checks");

    assert_http_auth_and_static_refusal(&url, &list_path, &run_id, eligible_id, static_id).await;

    let create_body = json!({"run_id": run_id, "finding_id": eligible_id});
    let (st1, body1) = call(
        &url,
        "POST",
        &list_path,
        Some("lead"),
        Some("k-create"),
        &create_body,
    )
    .await;
    assert_eq!(st1, StatusCode::CREATED);
    assert_eq!(body1["deduplicated"], false);
    let check_id = body1["check"]["check_id"]
        .as_str()
        .expect("check_id")
        .to_owned();

    let (st_replay, body_replay) = call(
        &url,
        "POST",
        &list_path,
        Some("lead"),
        Some("k-create"),
        &create_body,
    )
    .await;
    assert_eq!(st_replay, StatusCode::CREATED);
    assert_eq!(body_replay["reused"], true);
    assert_eq!(body_replay["check"], body1["check"]);

    let (st_dedup, body_dedup) = call(
        &url,
        "POST",
        &list_path,
        Some("lead"),
        Some("k-dedup"),
        &create_body,
    )
    .await;
    assert_eq!(st_dedup, StatusCode::CREATED);
    assert_eq!(body_dedup["deduplicated"], true);
    assert_eq!(body_dedup["check"]["check_id"], check_id);

    let (st_list, listed) = call(
        &url,
        "GET",
        &format!("{list_path}?state=ACTIVE"),
        Some("reader"),
        None,
        &Value::Null,
    )
    .await;
    assert_eq!(st_list, StatusCode::OK);
    assert_eq!(listed["items"].as_array().expect("items").len(), 1);

    assert_http_retire_lifecycle(&url, &list_path, &check_id).await;
}
