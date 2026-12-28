//! Persistence, deduplication, branch/repository/tenant isolation, single-settlement concurrency,
//! filtering, counts, and risk-acceptance contract for repository tracked findings (`#365`).
//! Runs on `SQLite` by default and on `PostgreSQL` when `SYCH_TEST_POSTGRES_URL` is set.

mod support;

use std::sync::Arc;

use sych_core::scm::{ProviderCapabilities, RepositoryRef};
use sych_core::tracked_findings::{
    TrackedCheckOutcome, TrackedDecision, TrackedFindingState, TrackedObservationKind,
    TrackedSourceKind,
};
use sych_core::{PolicySnapshotId, SourceSnapshotId, sha256};
use sych_storage::{
    Connection, MergedTrackedInput, Partition, Storage, StorageError, TrackedDecisionInput,
    TrackedFindingFilter, Visibility,
};

use support::at;
use support::database::TestDir;

async fn setup_repo_and_change(
    storage: &Storage,
    tenant_id: &str,
    external_id: &str,
    full_name: &str,
    change_key: &str,
) -> (i64, Partition, i64, String) {
    let conn = Connection {
        tenant_id: tenant_id.into(),
        connection_id: "gh".into(),
        provider_instance: "github.com".into(),
    };
    let repo = RepositoryRef {
        external_id: external_id.into(),
        full_name: full_name.into(),
    };
    storage
        .bind_repository(&conn, &repo, 7, &ProviderCapabilities::default(), at(0))
        .await
        .expect("bind repo");
    let repo_id = storage
        .repositories(tenant_id)
        .await
        .expect("repos")
        .into_iter()
        .find(|r| r.full_name == full_name)
        .expect("bound repo")
        .id;
    let part = conn.partition(&repo.external_id);
    let run = storage
        .begin_run(
            &part,
            change_key,
            &SourceSnapshotId(sha256(format!("snap:{change_key}").as_bytes())),
            &PolicySnapshotId(sha256(b"pol")),
            at(0),
        )
        .await
        .expect("begin run");
    let change_id = storage
        .run_view(tenant_id, &run.id.to_string())
        .await
        .expect("run_view")
        .expect("run")
        .change_id;
    (repo_id, part, change_id, run.id.to_string())
}

#[allow(clippy::too_many_arguments)]
fn merged_input<'a>(
    partition: &'a Partition,
    repository_id: i64,
    target_branch: &'a str,
    fingerprint: &'a str,
    change_id: i64,
    change_number: i64,
    run_id: &'a str,
    seen_at: i64,
) -> MergedTrackedInput<'a> {
    MergedTrackedInput {
        partition,
        repository_id,
        target_branch,
        fingerprint,
        category: "DEFECT",
        severity: "HIGH",
        title: "Missing guard",
        rule_id: Some("ORDER-01"),
        rule_version: Some(1),
        path: Some("src/orders.rs"),
        start_line: Some(10),
        end_line: Some(15),
        change_id,
        change_number: Some(change_number),
        run_id,
        finding_id: "finding-1",
        finding_row_id: None,
        head_sha: "head-1",
        merge_commit_sha: Some("merge-1"),
        evidence_ids: &[],
        seen_at,
    }
}

#[allow(clippy::too_many_arguments)]
async fn upsert_one(
    storage: &Storage,
    partition: &Partition,
    repository_id: i64,
    target_branch: &str,
    fingerprint: &str,
    change_id: i64,
    change_number: i64,
    run_id: &str,
    seen_at: i64,
) -> (i64, bool) {
    let input = merged_input(
        partition,
        repository_id,
        target_branch,
        fingerprint,
        change_id,
        change_number,
        run_id,
        seen_at,
    );
    storage
        .upsert_merged_tracked_finding(&input)
        .await
        .expect("upsert")
}

#[tokio::test]
async fn deduplicates_merged_observations() {
    let dir = TestDir::new().await;
    Storage::migrate(dir.config()).await.expect("migrate");
    let storage = Storage::open(dir.config()).await.expect("open");

    let (repo_a, part_a, ch1, run1) =
        setup_repo_and_change(&storage, "t1", "101", "acme/a", "acme/a#1").await;
    let (_, _, ch2, run2) =
        setup_repo_and_change(&storage, "t1", "101", "acme/a", "acme/a#2").await;

    let fp = sha256(b"same-defect").to_string();
    let (id1, fresh1) = upsert_one(
        &storage,
        &part_a,
        repo_a,
        "main",
        &fp,
        ch1,
        1,
        &run1,
        1_800_000_000,
    )
    .await;
    assert!(fresh1);
    assert_eq!(
        upsert_one(
            &storage,
            &part_a,
            repo_a,
            "main",
            &fp,
            ch1,
            1,
            &run1,
            1_800_000_000,
        )
        .await,
        (id1, false)
    );
    assert_eq!(
        upsert_one(
            &storage,
            &part_a,
            repo_a,
            "main",
            &fp,
            ch2,
            2,
            &run2,
            1_800_000_100,
        )
        .await,
        (id1, true)
    );

    let vis = Visibility {
        tenant_id: "t1",
        repositories: Some(&[repo_a]),
    };
    let (summary, obs) = storage
        .tracked_finding(vis, id1, 1_800_001_000)
        .await
        .expect("detail")
        .expect("visible");
    assert_eq!((summary.age_seconds, obs.len()), (1_000, 2));
    assert_eq!(obs[0].kind, TrackedObservationKind::MergedOpen);
    assert_eq!(obs[1].kind, TrackedObservationKind::ReobservedMerged);
}

#[tokio::test]
async fn isolates_repo_branch_and_tenant() {
    let dir = TestDir::new().await;
    Storage::migrate(dir.config()).await.expect("migrate");
    let storage = Storage::open(dir.config()).await.expect("open");

    let (repo_a, part_a, ch1, run1) =
        setup_repo_and_change(&storage, "t1", "101", "acme/a", "acme/a#1").await;
    let (repo_b, part_b, ch_b, run_b) =
        setup_repo_and_change(&storage, "t1", "102", "acme/b", "acme/b#1").await;
    let (repo_t2, part_t2, ch_t2, run_t2) =
        setup_repo_and_change(&storage, "t2", "101", "acme/a", "acme/a#1").await;

    let fp = sha256(b"same-defect").to_string();
    let (id1, _) = upsert_one(&storage, &part_a, repo_a, "main", &fp, ch1, 1, &run1, 100).await;
    let (id_rel, _) = upsert_one(
        &storage, &part_a, repo_a, "release", &fp, ch1, 1, &run1, 200,
    )
    .await;
    let (id_b, _) = upsert_one(&storage, &part_b, repo_b, "main", &fp, ch_b, 1, &run_b, 300).await;
    let (id_t2, _) = upsert_one(
        &storage, &part_t2, repo_t2, "main", &fp, ch_t2, 1, &run_t2, 400,
    )
    .await;
    assert_ne!(id_rel, id1);
    assert_ne!(id_b, id1);
    assert_ne!(id_t2, id1);

    let vis = Visibility {
        tenant_id: "t1",
        repositories: Some(&[repo_a]),
    };
    assert!(
        storage
            .tracked_finding(vis, id_b, 500)
            .await
            .expect("q")
            .is_none()
    );
    assert!(
        storage
            .tracked_finding(vis, id_t2, 500)
            .await
            .expect("q")
            .is_none()
    );

    let filter = TrackedFindingFilter {
        repository_id: Some(repo_a),
        target_branch: Some("main".into()),
        limit: 50,
        ..TrackedFindingFilter::default()
    };
    let main_list = storage
        .tracked_findings(vis, &filter, 500)
        .await
        .expect("list main");
    assert_eq!((main_list.items.len(), main_list.counts.open), (1, 1));
}

fn resolved_input<'a>(
    tracked_finding_id: i64,
    dedup_key: &'a str,
    change_id: i64,
    change_number: i64,
    run_id: &'a str,
    at: i64,
) -> TrackedDecisionInput<'a> {
    TrackedDecisionInput {
        tracked_finding_id,
        source_kind: TrackedSourceKind::MergedPr,
        dedup_key,
        change_id: Some(change_id),
        change_number: Some(change_number),
        run_id: Some(run_id),
        head_sha: Some("h-fix"),
        merge_commit_sha: Some("m-fix"),
        rule_version: Some(1),
        decision: TrackedDecision::Resolved {
            basis: format!("fixed in PR {change_number}"),
            evidence: vec![format!("ev-{change_number}")],
        },
        at,
    }
}

#[tokio::test]
async fn concurrent_delivery_closes_once_and_distinct_terminal_states_hold() {
    let dir = TestDir::new().await;
    Storage::migrate(dir.config()).await.expect("migrate");
    let storage = Arc::new(Storage::open(dir.config()).await.expect("open"));

    let (repo_a, part_a, ch1, run1) =
        setup_repo_and_change(&storage, "t1", "201", "acme/race", "acme/race#1").await;
    let (_, _, ch2, run2) =
        setup_repo_and_change(&storage, "t1", "201", "acme/race", "acme/race#2").await;
    let (_, _, ch3, run3) =
        setup_repo_and_change(&storage, "t1", "201", "acme/race", "acme/race#3").await;
    let fp_resolve = sha256(b"fp-resolve").to_string();

    let mut tasks = Vec::new();
    for _ in 0..4 {
        let (s, part, fp, r1) = (
            Arc::clone(&storage),
            part_a.clone(),
            fp_resolve.clone(),
            run1.clone(),
        );
        tasks.push(tokio::spawn(async move {
            let input = merged_input(&part, repo_a, "main", &fp, ch1, 1, &r1, 1_800_000_000);
            s.upsert_merged_tracked_finding(&input)
                .await
                .expect("concurrent upsert")
        }));
    }
    let mut results = Vec::new();
    for t in tasks {
        results.push(t.await.expect("join"));
    }
    let id = results[0].0;
    assert!(results.iter().all(|(other, _)| *other == id));
    assert_eq!(results.iter().filter(|(_, fresh)| *fresh).count(), 1);

    let key2 = format!("merged_pr:{ch2}:{run2}");
    let key3 = format!("merged_pr:{ch3}:{run3}");
    let d2 = resolved_input(id, &key2, ch2, 2, &run2, 1_800_000_200);
    let d3 = resolved_input(id, &key3, ch3, 3, &run3, 1_800_000_201);
    let (res1, res2) = tokio::join!(
        storage.apply_tracked_decision(&d2),
        storage.apply_tracked_decision(&d3),
    );
    assert_eq!(
        usize::from(res1.expect("r1")) + usize::from(res2.expect("r2")),
        1
    );

    let vis = Visibility {
        tenant_id: "t1",
        repositories: None,
    };
    let (summary, obs) = storage
        .tracked_finding(vis, id, 1_800_000_500)
        .await
        .expect("detail")
        .expect("found");
    assert_eq!(summary.state, TrackedFindingState::Resolved);
    assert_eq!(
        obs.iter()
            .filter(|o| o.kind == TrackedObservationKind::Resolved)
            .count(),
        1
    );
    assert!(matches!(
        storage
            .accept_tracked_finding_risk(vis, id, "triage", "too late", 1_800_000_600)
            .await,
        Err(StorageError::Conflict(_))
    ));

    let fp_accept = sha256(b"fp-accept").to_string();
    let risk_input = merged_input(
        &part_a,
        repo_a,
        "main",
        &fp_accept,
        ch1,
        1,
        &run1,
        1_800_000_000,
    );
    let (acc_id, _) = storage
        .upsert_merged_tracked_finding(&risk_input)
        .await
        .expect("upsert accept");
    let accepted = storage
        .accept_tracked_finding_risk(vis, acc_id, "triage-user", "retiring", 1_800_000_300)
        .await
        .expect("accept")
        .expect("summary");
    assert_eq!(accepted.state, TrackedFindingState::AcceptedRisk);
    assert_eq!(
        accepted.last_check_outcome,
        TrackedCheckOutcome::AcceptedRisk
    );
    assert_eq!(accepted.resolved_change_id, None);
}
