//! Real `PostgreSQL` persistence, deduplication, branch/tenant isolation, and concurrent
//! single-settlement contract for repository tracked findings (`#365`).

use std::sync::Arc;

use sych_core::scm::{ProviderCapabilities, RepositoryRef};
use sych_core::tracked_findings::{
    TrackedDecision, TrackedFindingState, TrackedObservationKind, TrackedSourceKind,
};
use sych_core::{PolicySnapshotId, SourceSnapshotId, sha256};
use sych_storage::{
    Connection, MergedTrackedInput, Partition, Storage, TrackedDecisionInput, TrackedFindingFilter,
    Visibility,
};
use tempfile::TempDir;

use super::at;
use super::import_support::PgFixture;

async fn seed_pg_changes(storage: &Storage, part: &Partition) -> Vec<(i64, String, i64)> {
    let mut changes = Vec::new();
    for num in [1_u64, 2, 3] {
        let run = storage
            .begin_run(
                part,
                &format!("acme/tracked#{num}"),
                &SourceSnapshotId(sha256(format!("snap:{num}").as_bytes())),
                &PolicySnapshotId(sha256(b"pol")),
                at(0),
            )
            .await
            .expect("begin run");
        let ch = storage
            .run_view("pg-tenant", &run.id.to_string())
            .await
            .expect("view")
            .expect("run")
            .change_id;
        changes.push((ch, run.id.to_string(), i64::try_from(num).expect("num")));
    }
    changes
}

fn pg_resolve<'a>(
    id: i64,
    key: &'a str,
    change_id: i64,
    num: i64,
    run_id: &'a str,
    at: i64,
) -> TrackedDecisionInput<'a> {
    TrackedDecisionInput {
        tracked_finding_id: id,
        source_kind: TrackedSourceKind::MergedPr,
        dedup_key: key,
        change_id: Some(change_id),
        change_number: Some(num),
        run_id: Some(run_id),
        head_sha: Some("h"),
        merge_commit_sha: Some("m"),
        rule_version: Some(1),
        decision: TrackedDecision::Resolved {
            basis: format!("fixed in {num}"),
            evidence: vec![format!("ev-{num}")],
        },
        at,
    }
}

fn pg_merged<'a>(
    part: &'a Partition,
    repo_id: i64,
    fp: &'a str,
    change_id: i64,
    num: i64,
    run_id: &'a str,
) -> MergedTrackedInput<'a> {
    MergedTrackedInput {
        partition: part,
        repository_id: repo_id,
        target_branch: "main",
        fingerprint: fp,
        category: "DEFECT",
        severity: "HIGH",
        title: "PG defect",
        rule_id: Some("RULE-1"),
        rule_version: Some(1),
        path: Some("src/pg.rs"),
        start_line: Some(10),
        end_line: Some(20),
        change_id,
        change_number: Some(num),
        run_id,
        finding_id: "f1",
        finding_row_id: None,
        head_sha: "h1",
        merge_commit_sha: Some("m1"),
        evidence_ids: &[],
        seen_at: 1_800_000_000,
    }
}

#[tokio::test]
#[ignore = "requires disposable local PostgreSQL 18.6 via SYCH_TEST_POSTGRES_URL; run explicitly"]
async fn postgres_tracked_findings_dedup_isolation_and_concurrent_settlement() {
    let dir = TempDir::new().expect("artifacts");
    let pg = PgFixture::new(dir.path()).await;
    let storage = Arc::new(Storage::open(&pg.config).await.expect("open postgres"));

    let conn = Connection {
        tenant_id: "pg-tenant".into(),
        connection_id: "gh".into(),
        provider_instance: "github.com".into(),
    };
    let repo = RepositoryRef {
        external_id: "601".into(),
        full_name: "acme/tracked".into(),
    };
    storage
        .bind_repository(&conn, &repo, 7, &ProviderCapabilities::default(), at(0))
        .await
        .expect("bind");
    let repo_id = storage.repositories("pg-tenant").await.expect("repos")[0].id;
    let part = conn.partition(&repo.external_id);
    let changes = seed_pg_changes(&storage, &part).await;

    let fp = sha256(b"pg-defect").to_string();
    let (ch1, r1, n1) = &changes[0];
    let (ch2, r2, n2) = &changes[1];
    let (ch3, r3, n3) = &changes[2];

    let upsert_input = pg_merged(&part, repo_id, &fp, *ch1, *n1, r1);
    let (a, b) = tokio::join!(
        storage.upsert_merged_tracked_finding(&upsert_input),
        storage.upsert_merged_tracked_finding(&upsert_input),
    );
    let ((id_a, fresh_a), (id_b, fresh_b)) = (a.expect("a"), b.expect("b"));
    assert_eq!(id_a, id_b);
    assert_eq!(usize::from(fresh_a) + usize::from(fresh_b), 1);

    let (key2, key3) = (
        format!("merged_pr:{ch2}:{r2}"),
        format!("merged_pr:{ch3}:{r3}"),
    );
    let (dec2, dec3) = (
        pg_resolve(id_a, &key2, *ch2, *n2, r2, 1_800_000_500),
        pg_resolve(id_a, &key3, *ch3, *n3, r3, 1_800_000_501),
    );
    let (s1, s2) = tokio::join!(
        storage.apply_tracked_decision(&dec2),
        storage.apply_tracked_decision(&dec3),
    );
    assert_eq!(
        usize::from(s1.expect("s1")) + usize::from(s2.expect("s2")),
        1
    );

    let vis = Visibility {
        tenant_id: "pg-tenant",
        repositories: None,
    };
    let list = storage
        .tracked_findings(
            vis,
            &TrackedFindingFilter {
                limit: 50,
                ..TrackedFindingFilter::default()
            },
            1_800_001_000,
        )
        .await
        .expect("list");
    assert_eq!((list.counts.total, list.counts.resolved), (1, 1));
    assert_eq!(list.items[0].state, TrackedFindingState::Resolved);

    let (_, obs) = storage
        .tracked_finding(vis, id_a, 1_800_001_000)
        .await
        .expect("detail")
        .expect("found");
    assert_eq!(
        obs.iter()
            .filter(|o| o.kind == TrackedObservationKind::Resolved)
            .count(),
        1
    );
    let other = Visibility {
        tenant_id: "other-tenant",
        repositories: None,
    };
    assert!(
        storage
            .tracked_finding(other, id_a, 1_800_001_000)
            .await
            .expect("other")
            .is_none()
    );

    drop(storage);
    pg.close().await;
}
