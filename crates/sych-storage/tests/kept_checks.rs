//! Persistence, deduplication, isolation, retirement idempotency, and audit-trail contracts
//! for kept regression checks on `SQLite` (mirrored on real `PostgreSQL` in `postgres.rs`).

mod support;

use sych_core::invariants::{FocusedTestSpec, InvariantDomain};
use sych_core::kept_checks::{KeptCheck, KeptCheckState, KeptScenario, canonical_dedup_key};
use sych_core::runtime_decision::{ComparisonPolicy, RuntimeExpectation};
use sych_core::scm::{ChangeSignal, ProviderCapabilities, RepositoryRef, WebhookEvent};
use sych_core::{
    FindingId, KeptCheckId, PolicySnapshotId, ResultId, RunId, SchemaVersion, SourceSnapshotId,
    Timestamp, sha256,
};
use sych_storage::{Connection, RetireKeptCheckOutcome, SaveKeptCheckOutcome, Storage, Visibility};

use support::{at, migrated};

fn sample_check(repo_id: i64, access_scope: &str, run_id: RunId, now: Timestamp) -> KeptCheck {
    let scenario = KeptScenario {
        schema_version: SchemaVersion,
        focused_test: FocusedTestSpec {
            name: "duplicate_event_idempotency".into(),
            domain: InvariantDomain::Idempotency,
            invariant_statement: "duplicate payment webhook charges once".into(),
            setup: "seed order".into(),
            action: "deliver payment.succeeded twice".into(),
            expected_events: vec!["charge_created".into()],
            target_tests: vec!["test_duplicate_webhook".into()],
        },
        expectations: vec![RuntimeExpectation::EventCountEquals {
            observation_id: "payment".into(),
            event_name: "charge_created".into(),
            expected_count: 1,
        }],
        policy: ComparisonPolicy::default(),
        seed: Some("seed-1".into()),
        typed_checks: None,
    };
    let scope_paths = vec!["src/payments/webhook.rs".into()];
    KeptCheck {
        schema_version: SchemaVersion,
        check_id: KeptCheckId::new_v7(),
        repository_id: repo_id,
        access_scope: access_scope.to_owned(),
        dedup_key: canonical_dedup_key("idempotency-obs", &scenario, &scope_paths),
        state: KeptCheckState::Active,
        title: "Duplicate webhook creates two charges".into(),
        profile_name: "idempotency-obs".into(),
        profile_image_digest:
            "alpine:3.20@sha256:0000000000000000000000000000000000000000000000000000000000000000"
                .into(),
        scenario,
        scope_paths,
        source_change_id: None,
        source_change_number: Some(42),
        source_head_oid: "sha1:2222222222222222222222222222222222222222".into(),
        source_base_oid: "sha1:1111111111111111111111111111111111111111".into(),
        source_run_id: run_id,
        source_result_id: ResultId::new_v7(),
        source_finding_id: FindingId::new_v7(),
        source_fingerprint: sha256(b"fp-1"),
        created_by: "maintainer-1".into(),
        created_at: now,
        retired_by: None,
        retired_reason: None,
        retired_at: None,
    }
}

async fn assert_isolation(
    storage: &Storage,
    primary_repo_id: i64,
    sibling_repo_id: i64,
    access_scope: &str,
    check_id: KeptCheckId,
    now: Timestamp,
) {
    let vis_a = Visibility {
        tenant_id: "tenant-a",
        repositories: None,
    };
    let vis_b = Visibility {
        tenant_id: "tenant-b",
        repositories: None,
    };
    assert_eq!(
        storage
            .list_kept_checks(vis_a, primary_repo_id, Some(KeptCheckState::Active))
            .await
            .expect("list primary")
            .len(),
        1
    );
    assert_eq!(
        storage
            .list_kept_checks(vis_a, sibling_repo_id, Some(KeptCheckState::Active))
            .await
            .expect("list sibling"),
        Vec::<KeptCheck>::new()
    );
    assert_eq!(
        storage
            .list_kept_checks(vis_b, primary_repo_id, None)
            .await
            .expect("list tenant b"),
        Vec::<KeptCheck>::new()
    );
    assert!(
        storage
            .retire_kept_check(vis_b, check_id, "attacker", "hijack", now)
            .await
            .expect("cross-tenant retire")
            .is_none(),
        "cross-tenant retirement must return None (404)"
    );
    assert_eq!(
        storage
            .active_kept_checks_for_repo("tenant-a", primary_repo_id, "other-scope")
            .await
            .expect("wrong scope"),
        Vec::<KeptCheck>::new()
    );
    assert_eq!(
        storage
            .active_kept_checks_for_repo("tenant-a", primary_repo_id, access_scope)
            .await
            .expect("active scope")
            .len(),
        1
    );
}

async fn assert_retire_revive_and_audit(
    storage: &Storage,
    primary_repo_id: i64,
    access_scope: &str,
    original: &KeptCheck,
) {
    let vis_a = Visibility {
        tenant_id: "tenant-a",
        repositories: None,
    };
    let retired1 = storage
        .retire_kept_check(
            vis_a,
            original.check_id,
            "maintainer-2",
            "superseded",
            at(100),
        )
        .await
        .expect("retire 1")
        .expect("found");
    assert_eq!(
        retired1,
        RetireKeptCheckOutcome {
            check_id: original.check_id,
            state: KeptCheckState::Retired,
            already_retired: false,
        }
    );
    let retired2 = storage
        .retire_kept_check(
            vis_a,
            original.check_id,
            "maintainer-2",
            "superseded",
            at(200),
        )
        .await
        .expect("retire 2")
        .expect("found");
    assert!(retired2.already_retired);
    assert_eq!(
        storage
            .active_kept_checks_for_repo("tenant-a", primary_repo_id, access_scope)
            .await
            .expect("after retire"),
        Vec::<KeptCheck>::new()
    );

    let mut revived = original.clone();
    revived.check_id = KeptCheckId::new_v7();
    let (saved3, outcome3) = storage
        .save_kept_check("tenant-a", &revived)
        .await
        .expect("save revived");
    assert_eq!(outcome3, SaveKeptCheckOutcome::Created);
    assert_ne!(saved3.check_id, original.check_id);

    let audit = storage
        .audit_events(vis_a, false, None, None, 20)
        .await
        .expect("audit");
    let actions: Vec<&str> = audit.items.iter().map(|e| e.action.as_str()).collect();
    assert!(actions.contains(&"KEPT_CHECK_CREATED"), "{actions:?}");
    assert!(actions.contains(&"KEPT_CHECK_RETIRED"), "{actions:?}");
    assert_eq!(
        actions
            .iter()
            .filter(|a| **a == "KEPT_CHECK_RETIRED")
            .count(),
        1,
        "idempotent second retire must not duplicate audit events"
    );
}

async fn seed_repos_and_run(storage: &Storage, now: Timestamp) -> (i64, i64, String, RunId) {
    let conn_a = Connection {
        tenant_id: "tenant-a".into(),
        connection_id: "gh".into(),
        provider_instance: "github.com".into(),
    };
    let conn_b = Connection {
        tenant_id: "tenant-b".into(),
        connection_id: "gh".into(),
        provider_instance: "github.com".into(),
    };
    let payments_repo = RepositoryRef {
        external_id: "101".into(),
        full_name: "acme/payments".into(),
    };
    let billing_repo = RepositoryRef {
        external_id: "102".into(),
        full_name: "acme/billing".into(),
    };
    let foreign_repo = RepositoryRef {
        external_id: "201".into(),
        full_name: "other/payments".into(),
    };
    storage
        .bind_repository(
            &conn_a,
            &payments_repo,
            1,
            &ProviderCapabilities::default(),
            now,
        )
        .await
        .expect("bind payments");
    storage
        .bind_repository(
            &conn_a,
            &billing_repo,
            1,
            &ProviderCapabilities::default(),
            now,
        )
        .await
        .expect("bind billing");
    storage
        .bind_repository(
            &conn_b,
            &foreign_repo,
            2,
            &ProviderCapabilities::default(),
            now,
        )
        .await
        .expect("bind foreign");

    let event = WebhookEvent {
        event: "pull_request".into(),
        action: Some("opened".into()),
        repository: Some(payments_repo.clone()),
        installation_id: Some(1),
        change_numbers: vec![42],
        fork: false,
        sender: Some("dev".into()),
        signal: Some(ChangeSignal::Opened),
        comment_id: None,
        comment_created_at: None,
    };
    storage
        .admit(&conn_a, "d1", &sha256(b"d1"), &event, true, now)
        .await
        .expect("admit");

    let bound = storage.repositories("tenant-a").await.expect("repos");
    let primary_id = bound
        .iter()
        .find(|r| r.full_name == "acme/payments")
        .expect("payments")
        .id;
    let sibling_id = bound
        .iter()
        .find(|r| r.full_name == "acme/billing")
        .expect("billing")
        .id;
    let partition = conn_a.partition(&payments_repo.external_id);
    let run = storage
        .begin_run(
            &partition,
            "acme/payments#42",
            &SourceSnapshotId(sha256(b"snap")),
            &PolicySnapshotId(sha256(b"pol")),
            now,
        )
        .await
        .expect("begin run");
    (primary_id, sibling_id, partition.access_scope, run.id)
}

#[tokio::test]
async fn sqlite_kept_checks_persistence_dedup_isolation_and_retire_idempotency() {
    let (_dir, storage) = migrated().await;
    let now = at(0);
    let (primary_id, sibling_id, access_scope, run_id) = seed_repos_and_run(&storage, now).await;

    let check1 = sample_check(primary_id, &access_scope, run_id, now);
    let (saved1, outcome1) = storage
        .save_kept_check("tenant-a", &check1)
        .await
        .expect("save 1");
    assert_eq!(outcome1, SaveKeptCheckOutcome::Created);
    assert_eq!(saved1.check_id, check1.check_id);

    let mut dup = check1.clone();
    dup.check_id = KeptCheckId::new_v7();
    let (saved2, outcome2) = storage
        .save_kept_check("tenant-a", &dup)
        .await
        .expect("save dup");
    assert_eq!(outcome2, SaveKeptCheckOutcome::Deduplicated);
    assert_eq!(saved2.check_id, check1.check_id);

    assert_isolation(
        &storage,
        primary_id,
        sibling_id,
        &access_scope,
        check1.check_id,
        now,
    )
    .await;
    assert_retire_revive_and_audit(&storage, primary_id, &access_scope, &check1).await;
}
