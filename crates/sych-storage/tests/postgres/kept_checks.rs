//! Real `PostgreSQL` persistence, deduplication, isolation, and retirement idempotency contract
//! for kept regression checks (`#362`).

use sych_core::invariants::{FocusedTestSpec, InvariantDomain};
use sych_core::kept_checks::{KeptCheck, KeptCheckState, KeptScenario, canonical_dedup_key};
use sych_core::runtime_decision::{ComparisonPolicy, RuntimeExpectation};
use sych_core::scm::{ProviderCapabilities, RepositoryRef};
use sych_core::{
    FindingId, KeptCheckId, PolicySnapshotId, ResultId, RunId, SchemaVersion, SourceSnapshotId,
    Timestamp, sha256,
};
use sych_storage::{Connection, SaveKeptCheckOutcome, Storage, Visibility};
use tempfile::TempDir;

use super::at;
use super::import_support::PgFixture;

fn sample_pg_check(repo_id: i64, access_scope: &str, run_id: RunId, now: Timestamp) -> KeptCheck {
    let scenario = KeptScenario {
        schema_version: SchemaVersion,
        focused_test: FocusedTestSpec {
            name: "dup_event".into(),
            domain: InvariantDomain::Idempotency,
            invariant_statement: "duplicate event emits once".into(),
            setup: "seed".into(),
            action: "deliver twice".into(),
            expected_events: vec!["charge_created".into()],
            target_tests: vec!["test_dup".into()],
        },
        expectations: vec![RuntimeExpectation::EventCountEquals {
            observation_id: "payment".into(),
            event_name: "charge_created".into(),
            expected_count: 1,
        }],
        policy: ComparisonPolicy::default(),
        seed: Some("seed-pg".into()),
        typed_checks: None,
    };
    let scope_paths = vec!["src/orders.rs".into()];
    KeptCheck {
        schema_version: SchemaVersion,
        check_id: KeptCheckId::new_v7(),
        repository_id: repo_id,
        access_scope: access_scope.to_owned(),
        dedup_key: canonical_dedup_key("idempotency-obs", &scenario, &scope_paths),
        state: KeptCheckState::Active,
        title: "Duplicate event regression".into(),
        profile_name: "idempotency-obs".into(),
        profile_image_digest:
            "alpine:3.20@sha256:0000000000000000000000000000000000000000000000000000000000000000"
                .into(),
        scenario,
        scope_paths,
        source_change_id: None,
        source_change_number: Some(7),
        source_head_oid: "sha1:2222222222222222222222222222222222222222".into(),
        source_base_oid: "sha1:1111111111111111111111111111111111111111".into(),
        source_run_id: run_id,
        source_result_id: ResultId::new_v7(),
        source_finding_id: FindingId::new_v7(),
        source_fingerprint: sha256(b"fp"),
        created_by: "maintainer".into(),
        created_at: now,
        retired_by: None,
        retired_reason: None,
        retired_at: None,
    }
}

#[tokio::test]
#[ignore = "requires disposable local PostgreSQL 18.6 via SYCH_TEST_POSTGRES_URL; run explicitly"]
async fn postgres_kept_checks_persistence_dedup_isolation_and_retire_idempotency() {
    let dir = TempDir::new().expect("artifacts");
    let pg = PgFixture::new(dir.path()).await;
    let storage = Storage::open(&pg.config).await.expect("open postgres");

    let conn = Connection {
        tenant_id: "pg-tenant".into(),
        connection_id: "gh".into(),
        provider_instance: "github.com".into(),
    };
    let repo = RepositoryRef {
        external_id: "501".into(),
        full_name: "acme/orders".into(),
    };
    let now = at(0);
    storage
        .bind_repository(&conn, &repo, 7, &ProviderCapabilities::default(), now)
        .await
        .expect("bind");
    let vis = Visibility {
        tenant_id: "pg-tenant",
        repositories: None,
    };
    let repo_id = storage.repositories("pg-tenant").await.expect("repos")[0].id;
    let part = conn.partition(&repo.external_id);
    let run = storage
        .begin_run(
            &part,
            "acme/orders#7",
            &SourceSnapshotId(sha256(b"snap")),
            &PolicySnapshotId(sha256(b"pol")),
            now,
        )
        .await
        .expect("run");

    let check = sample_pg_check(repo_id, &part.access_scope, run.id, now);
    let (first, out1) = storage
        .save_kept_check("pg-tenant", &check)
        .await
        .expect("save 1");
    assert_eq!(out1, SaveKeptCheckOutcome::Created);
    let mut dup = check.clone();
    dup.check_id = KeptCheckId::new_v7();
    let (second, out2) = storage
        .save_kept_check("pg-tenant", &dup)
        .await
        .expect("save 2");
    assert_eq!(out2, SaveKeptCheckOutcome::Deduplicated);
    assert_eq!(second.check_id, first.check_id);

    let other_vis = Visibility {
        tenant_id: "other-tenant",
        repositories: None,
    };
    assert!(
        storage
            .retire_kept_check(other_vis, first.check_id, "x", "y", now)
            .await
            .expect("cross-tenant")
            .is_none()
    );
    let r1 = storage
        .retire_kept_check(vis, first.check_id, "maintainer", "done", at(50))
        .await
        .expect("retire 1")
        .expect("found");
    assert!(!r1.already_retired);
    let r2 = storage
        .retire_kept_check(vis, first.check_id, "maintainer", "done", at(60))
        .await
        .expect("retire 2")
        .expect("found");
    assert!(r2.already_retired);

    drop(storage);
    pg.close().await;
}
