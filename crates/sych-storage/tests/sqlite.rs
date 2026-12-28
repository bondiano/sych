//! Storage contract on a real `SQLite` file and artifact directory.

use std::fs;
use std::path::{Path, PathBuf};

use sych_core::{
    GitObjectId, PolicySnapshotId, ReviewResult, RunId, SourceSnapshotId, Timestamp, decode, sha256,
};
use sych_storage::{
    ArtifactKind, Database, LocalHeadPin, Partition, PruneReason, RunHandle, Storage, StorageError,
    StoreConfig, TENANT_LOCAL,
};
use tempfile::TempDir;

const T0: i64 = 1_800_000_000;
const HOUR: i64 = 3600;
const DAY: i64 = 86_400;

fn at(offset: i64) -> Timestamp {
    Timestamp::from_second(T0 + offset).expect("timestamp")
}

fn config(dir: &Path) -> StoreConfig {
    StoreConfig {
        database: Database::Sqlite(dir.join("db/sych.db")),
        artifacts: dir.join("artifacts"),
    }
}

fn partition() -> Partition {
    Partition {
        tenant_id: TENANT_LOCAL.into(),
        access_scope: "local:repo".into(),
    }
}

async fn migrated() -> (TempDir, Storage) {
    let dir = tempfile::tempdir().expect("tempdir");
    Storage::migrate(&config(dir.path()))
        .await
        .expect("migrate");
    let storage = Storage::open(&config(dir.path())).await.expect("open");
    (dir, storage)
}

fn result_for(run: &RunHandle) -> ReviewResult {
    let text = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/core/v1/review-result.json"),
    )
    .expect("fixture");
    let mut result: ReviewResult = decode(&text).expect("fixture decodes");
    result.run_id = run.id;
    result.review_revision = run.generation;
    result
}

async fn begin(storage: &Storage, change: &str) -> RunHandle {
    storage
        .begin_run(
            &partition(),
            change,
            &SourceSnapshotId(sha256(b"snapshot")),
            &PolicySnapshotId(sha256(b"policy")),
            at(0),
        )
        .await
        .expect("begin")
}

async fn completed(storage: &Storage) -> (RunHandle, ReviewResult) {
    let run = begin(storage, "main...feature").await;
    let result = complete(storage, &run).await;
    (run, result)
}

async fn complete(storage: &Storage, run: &RunHandle) -> ReviewResult {
    let result = result_for(run);
    storage
        .put_artifact(
            run,
            "source_snapshot",
            ArtifactKind::SourceSnapshot,
            &"snapshot",
            at(0),
        )
        .await
        .expect("put snapshot");
    let digest = storage
        .put_artifact(
            run,
            "review_result",
            ArtifactKind::ReviewResult,
            &result,
            at(0),
        )
        .await
        .expect("put result");
    storage
        .complete_run(run, &result, &digest, at(1))
        .await
        .expect("complete");
    result
}

#[tokio::test]
async fn local_head_lives_with_its_run_and_source_snapshot() {
    let (dir, storage) = migrated().await;
    let oid: GitObjectId = format!("sha1:{}", "a".repeat(40)).parse().expect("oid");
    let pin = LocalHeadPin {
        git_dir: dir.path().to_str().expect("path"),
        oid: &oid,
    };
    let run = storage
        .begin_run_with_local_head(
            &partition(),
            "local head",
            &SourceSnapshotId(sha256(b"snapshot")),
            &PolicySnapshotId(sha256(b"policy")),
            at(0),
            Some(pin),
        )
        .await
        .expect("begin");
    let prune = async |offset| {
        storage
            .prunable_local_heads(at(offset))
            .await
            .expect("local heads")
    };
    assert!(prune(8 * DAY).await.is_empty(), "active run");
    complete(&storage, &run).await;
    assert!(prune(7 * DAY - 1).await.is_empty(), "retained source");
    let expired = prune(7 * DAY).await;
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].oid, oid);
    assert_eq!(expired[0].git_dir, dir.path());
    assert_eq!(expired[0].run, run.id);
    storage
        .forget_local_head(&expired[0])
        .await
        .expect("forget");
    assert!(prune(8 * DAY).await.is_empty());
}

#[tokio::test]
async fn regular_open_requires_an_explicit_migration() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg = config(dir.path());
    assert!(matches!(
        Storage::open(&cfg).await,
        Err(StorageError::NotMigrated(_))
    ));
    assert!(
        !dir.path().join("db/sych.db").exists(),
        "open never creates a database"
    );
    let files = fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations/sqlite"))
        .expect("migrations")
        .count();
    let all: Vec<i64> = (1..=i64::try_from(files).expect("few")).collect();
    assert_eq!(Storage::migrate(&cfg).await.expect("migrate"), all);
    assert!(
        Storage::migrate(&cfg).await.expect("again").is_empty(),
        "{:?}",
        Storage::migrate(&cfg).await.expect("again")
    );
    Storage::open(&cfg).await.expect("open after migrate");
}

#[tokio::test]
async fn local_review_and_explicit_migrate_can_initialize_the_same_store() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg = config(dir.path());
    let (local, second, migration) = tokio::join!(
        Storage::open_local(&cfg),
        Storage::open_local(&cfg),
        Storage::migrate(&cfg),
    );
    migration.expect("explicit migration");
    let run = begin(&local.expect("local storage"), "feature").await;
    let stored = second
        .expect("second local storage")
        .run_handle(TENANT_LOCAL, run.id)
        .await
        .expect("run from the shared database");
    assert_eq!(stored.id, run.id);
}

#[tokio::test]
async fn saved_result_survives_reopen_and_generations_increase() {
    let (dir, storage) = migrated().await;
    let (run, result) = completed(&storage).await;
    assert_eq!(run.generation, 1);
    assert_eq!(begin(&storage, "main...feature").await.generation, 2);
    drop(storage);

    let reopened = Storage::open(&config(dir.path())).await.expect("reopen");
    assert_eq!(
        reopened
            .load_result(TENANT_LOCAL, run.id)
            .await
            .expect("load"),
        result
    );
    assert_eq!(
        reopened
            .run_state(TENANT_LOCAL, run.id)
            .await
            .expect("state"),
        "COMPLETED"
    );
    assert!(matches!(
        reopened.load_result("other-tenant", run.id).await,
        Err(StorageError::UnknownRun(_))
    ));
    // A successor finds the run of its parent result, for this tenant only.
    assert_eq!(
        reopened
            .run_of_result(TENANT_LOCAL, result.result_id)
            .await
            .expect("lookup"),
        Some(run.id)
    );
    assert_eq!(
        reopened
            .run_of_result("other-tenant", result.result_id)
            .await
            .expect("lookup"),
        None
    );
}

#[tokio::test]
async fn pointer_commit_fails_without_durable_result_bytes() {
    let (dir, storage) = migrated().await;
    let run = begin(&storage, "c").await;
    let result = result_for(&run);
    let missing = sha256(b"never stored");
    assert!(matches!(
        storage.complete_run(&run, &result, &missing, at(1)).await,
        Err(StorageError::Conflict(_))
    ));
    let digest = storage
        .put_artifact(
            &run,
            "review_result",
            ArtifactKind::ReviewResult,
            &result,
            at(0),
        )
        .await
        .expect("put");
    // Bytes lost after the row was written: the pointer must not be committed.
    for entry in walk(&dir.path().join("artifacts")) {
        fs::remove_file(entry).expect("remove");
    }
    assert!(matches!(
        storage.complete_run(&run, &result, &digest, at(1)).await,
        Err(StorageError::ArtifactUnavailable(_))
    ));
    assert_eq!(
        storage
            .run_state(TENANT_LOCAL, run.id)
            .await
            .expect("state"),
        "RUNNING"
    );
    storage
        .fail_run(&run, "result not durable", at(2))
        .await
        .expect("fail");
    assert!(matches!(
        storage.load_result(TENANT_LOCAL, run.id).await,
        Err(StorageError::NotCompleted { state, .. }) if state == "FAILED"
    ));
}

#[tokio::test]
async fn result_of_another_run_is_rejected() {
    let (_dir, storage) = migrated().await;
    let run = begin(&storage, "c").await;
    let mut result = result_for(&run);
    result.run_id = RunId::new_v7();
    let digest = storage
        .put_artifact(
            &run,
            "review_result",
            ArtifactKind::ReviewResult,
            &result,
            at(0),
        )
        .await
        .expect("put");
    assert!(matches!(
        storage.complete_run(&run, &result, &digest, at(1)).await,
        Err(StorageError::Conflict(_))
    ));
}

#[tokio::test]
async fn gc_keeps_pins_and_retention_and_removes_orphans_after_grace() {
    let (_dir, storage) = migrated().await;
    let (done, _) = completed(&storage).await;

    let active = begin(&storage, "active").await;
    storage
        .put_artifact(
            &active,
            "scratch",
            ArtifactKind::EvidenceManifest,
            &"active",
            at(0),
        )
        .await
        .expect("put");
    let failed = begin(&storage, "failed").await;
    storage
        .put_artifact(
            &failed,
            "scratch",
            ArtifactKind::EvidenceManifest,
            &"failed",
            at(0),
        )
        .await
        .expect("put");
    storage
        .fail_run(&failed, "boom", at(1))
        .await
        .expect("fail");

    let within_grace = storage.prune(at(HOUR - 1), false).await.expect("prune");
    assert!(within_grace.candidates.is_empty(), "{within_grace:?}");

    let dry = storage.prune(at(2 * HOUR), true).await.expect("dry run");
    assert_eq!(dry.deleted, 0);
    assert_eq!(dry.candidates.len(), 1);
    assert_eq!(dry.candidates[0].reason, PruneReason::Orphan);
    let again = storage.prune(at(2 * HOUR), false).await.expect("prune");
    assert_eq!((again.deleted, again.candidates.len()), (1, 1));

    // Source expires after 7 days, the result after 30; the active pin never does.
    let week = storage.prune(at(8 * DAY), false).await.expect("prune");
    let kinds: Vec<_> = week
        .candidates
        .iter()
        .map(|c| (c.kind.as_str(), c.reason))
        .collect();
    assert_eq!(kinds, [("source_snapshot", PruneReason::RetentionExpired)]);
    storage
        .load_result(TENANT_LOCAL, done.id)
        .await
        .expect("result still there");

    let month = storage.prune(at(31 * DAY), false).await.expect("prune");
    assert_eq!(month.candidates.len(), 1);
    assert!(matches!(
        storage.load_result(TENANT_LOCAL, done.id).await,
        Err(StorageError::ArtifactUnavailable(_))
    ));
    assert!(
        storage
            .prune(at(365 * DAY), false)
            .await
            .expect("prune")
            .candidates
            .is_empty(),
        "{:?}",
        storage
            .prune(at(365 * DAY), false)
            .await
            .expect("prune")
            .candidates
    );
}

#[tokio::test]
async fn tampered_artifact_fails_its_hash_check() {
    let (dir, storage) = migrated().await;
    let (run, _) = completed(&storage).await;
    for entry in walk(&dir.path().join("artifacts")) {
        fs::write(entry, b"{}").expect("tamper");
    }
    assert!(matches!(
        storage.load_result(TENANT_LOCAL, run.id).await,
        Err(StorageError::Corrupt(_))
    ));
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).expect("dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

#[tokio::test]
async fn artifacts_load_by_role_and_cancelled_run_has_no_result() {
    let (_dir, storage) = migrated().await;
    let (run, result) = completed(&storage).await;
    let loaded: ReviewResult = storage
        .load_artifact(TENANT_LOCAL, run.id, "review_result")
        .await
        .expect("load by role");
    assert_eq!(loaded, result);
    assert!(matches!(
        storage
            .load_artifact::<ReviewResult>("other-tenant", run.id, "review_result")
            .await,
        Err(StorageError::Corrupt(_))
    ));

    let cancelled = begin(&storage, "main...cancelled").await;
    storage.cancel_run(&cancelled, at(2)).await.expect("cancel");
    assert_eq!(
        storage
            .run_state(TENANT_LOCAL, cancelled.id)
            .await
            .expect("state"),
        "CANCELLED"
    );
    assert!(matches!(
        storage.load_result(TENANT_LOCAL, cancelled.id).await,
        Err(StorageError::NotCompleted { .. })
    ));
}

#[tokio::test]
async fn documents_load_by_role_prefix_only_in_their_partition() {
    let (_dir, storage) = migrated().await;
    let run = begin(&storage, "main...checkpoints").await;
    for (role, value) in [
        ("checkpoint/a", "first"),
        ("checkpoint/b", "second"),
        ("facts", "other"),
    ] {
        let document = serde_json::json!({ "schema_version": 1, "value": value });
        storage
            .put_artifact(&run, role, ArtifactKind::Checkpoint, &document, at(0))
            .await
            .expect("put");
    }
    let found: Vec<serde_json::Value> = storage
        .load_artifacts(&run.partition, run.id, "checkpoint/")
        .await
        .expect("load");
    let mut found: Vec<&str> = found.iter().filter_map(|d| d["value"].as_str()).collect();
    found.sort_unstable();
    assert_eq!(found, ["first", "second"]);

    let elsewhere = Partition {
        access_scope: "local:other-repo".into(),
        ..partition()
    };
    let none: Vec<serde_json::Value> = storage
        .load_artifacts(&elsewhere, run.id, "checkpoint/")
        .await
        .expect("load");
    assert!(none.is_empty(), "another access scope sees nothing");
}

#[tokio::test]
async fn expectation_set_loads_latest_by_role_within_partition_only() {
    let (_dir, storage) = migrated().await;
    let role = "expectations/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    let run1 = storage
        .begin_run(
            &partition(),
            "main...head-a",
            &SourceSnapshotId(sha256(b"snap-a")),
            &PolicySnapshotId(sha256(b"policy")),
            at(10),
        )
        .await
        .expect("begin run1");
    let doc1 = serde_json::json!({ "schema_version": 1, "version": "first" });
    storage
        .put_artifact(&run1, role, ArtifactKind::ExpectationSet, &doc1, at(10))
        .await
        .expect("put run1");
    // Uncompleted run must not be served yet.
    let pending: Option<serde_json::Value> = storage
        .load_latest_role_artifact(&run1.partition, role)
        .await
        .expect("load pending");
    assert!(pending.is_none());
    complete(&storage, &run1).await;

    let run2 = storage
        .begin_run(
            &partition(),
            "main...head-b",
            &SourceSnapshotId(sha256(b"snap-b")),
            &PolicySnapshotId(sha256(b"policy")),
            at(20),
        )
        .await
        .expect("begin run2");
    let doc2 = serde_json::json!({ "schema_version": 1, "version": "second" });
    storage
        .put_artifact(&run2, role, ArtifactKind::ExpectationSet, &doc2, at(20))
        .await
        .expect("put run2");
    complete(&storage, &run2).await;

    let latest: Option<serde_json::Value> = storage
        .load_latest_role_artifact(&run2.partition, role)
        .await
        .expect("load latest");
    assert_eq!(
        latest.as_ref().and_then(|v| v["version"].as_str()),
        Some("second")
    );

    let missing: Option<serde_json::Value> = storage
        .load_latest_role_artifact(&run2.partition, "expectations/nonexistent")
        .await
        .expect("load missing");
    assert!(missing.is_none());

    let other_scope = Partition {
        access_scope: "local:other-repo".into(),
        ..partition()
    };
    let isolated: Option<serde_json::Value> = storage
        .load_latest_role_artifact(&other_scope, role)
        .await
        .expect("load other scope");
    assert!(
        isolated.is_none(),
        "partition isolation must hide other scopes"
    );
}

#[tokio::test]
async fn browser_artifacts_enforce_tenant_isolation_and_7_day_retention() {
    let (_dir, storage) = migrated().await;
    let role = "browser_artifact/head-r1-checkout-final.png";
    let png_bytes = b"\x89PNG\r\n\x1a\nredacted-png-payload";

    let run = storage
        .begin_run(
            &partition(),
            "main...head-browser",
            &SourceSnapshotId(sha256(b"snap-browser")),
            &PolicySnapshotId(sha256(b"policy-browser")),
            at(0),
        )
        .await
        .expect("begin run");
    storage
        .put_raw_artifact(&run, role, ArtifactKind::BrowserArtifact, png_bytes, at(0))
        .await
        .expect("put browser artifact");
    complete(&storage, &run).await;

    // Authorized tenant can read the raw artifact bytes before retention expires.
    let loaded = storage
        .load_raw_artifact(TENANT_LOCAL, run.id, role)
        .await
        .expect("load raw artifact");
    assert_eq!(loaded.as_deref(), Some(png_bytes.as_slice()));

    // Another tenant cannot see the artifact.
    let other_tenant = storage
        .load_raw_artifact("other-tenant", run.id, role)
        .await
        .expect("other tenant lookup");
    assert!(other_tenant.is_none());

    // After 7 days + 1 second, GC prunes the browser artifact while keeping the 30-day result.
    let after_7_days = at(7 * 86_400 + 1);
    let pruned = storage.prune(after_7_days, false).await.expect("prune");
    assert!(
        pruned
            .candidates
            .iter()
            .any(|c| c.kind == "browser_artifact"),
        "{pruned:?}"
    );
    assert!(matches!(
        storage.load_raw_artifact(TENANT_LOCAL, run.id, role).await,
        Err(StorageError::ArtifactUnavailable(_))
    ));
}
