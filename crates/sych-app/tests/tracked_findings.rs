//! End-to-end server, engine, and `/v1/tracked-findings` API tests covering all five acceptance
//! criteria of Issue #365.

use std::collections::BTreeMap;

use reqwest::StatusCode;
use serde_json::{Value, json};
use sych_core::suggest::RuleVersions;
use sych_core::{
    ChangeStatus, ComparisonMode, ContentKind, Coverage, DiffManifest, FileChange, FileSide,
    GitHashAlgorithm, GitObjectId, PolicySnapshotId, ProjectScope, ReviewResult, RunFacts, RunId,
    SchemaVersion, SnapshotHeadKind, SourceSnapshot, SourceSnapshotId, sha256,
};
use sych_storage::ArtifactKind;

mod fake_github;
mod http;
#[path = "tracked_findings/support.rs"]
mod support;
mod world;

use fake_github::lock;
use http::listen;
use support::*;
use world::{World, advance, now, world};

#[tokio::test(flavor = "current_thread")]
async fn merged_pr_deduplication_and_non_debt_exclusions() {
    let w = world(None).await;
    let url = listen(&w).await;
    lock(&w.fake)
        .permissions
        .insert("dev".into(), "write".into());

    let head10 = seed_mixed_pr10(&w).await;
    let pubs_before = w.app.storage.publications_of(1).await.expect("pubs").len();
    merge_pr(&w, 10, &head10, "merge-10", "merge-10-a").await;
    pr_webhook(&w, 10, "merge-10-b", "closed", &head10, true).await;
    w.schedule(6).await;

    let (st, list) = get(&url, "reader", "/v1/tracked-findings").await;
    assert_eq!(
        (st, list["counts"]["total"].as_i64()),
        (StatusCode::OK, Some(1))
    );
    let id = list["items"][0]["id"].as_i64().expect("id");

    // Closed without merging and unreviewed merge head create no debt.
    let head11 =
        seed_single_rule_pr(&w, 11, "src/closed.rs", "pub fn c() {}\n", "fp-c", "Closed").await;
    w.engine.lineage_once().await.expect("lineage");
    set_pull(&w, 11, &head11, "main", "closed", false, None, None);
    pr_webhook(&w, 11, "close-11", "closed", &head11, false).await;
    w.schedule(6).await;

    let _head12a =
        seed_single_rule_pr(&w, 12, "src/unrev.rs", "pub fn u1() {}\n", "fp-u", "Unrev").await;
    w.engine.lineage_once().await.expect("lineage");
    let head12b = commit_branch(&w, "pr-12b", "src/unrev.rs", "pub fn u2() {}\n");
    merge_pr(&w, 12, &head12b, "merge-12b", "merge-12").await;

    let head13 = seed_single_rule_pr(
        &w,
        13,
        "src/orders.rs",
        "pub fn o2() {}\n",
        "fp-shared",
        "Missing guard",
    )
    .await;
    merge_pr(&w, 13, &head13, "merge-13", "merge-13").await;

    let (_, detail) = get(&url, "reader", &format!("/v1/tracked-findings/{id}")).await;
    assert_eq!(detail["observations"].as_array().map(Vec::len), Some(2));
    assert_eq!(detail["observations"][0]["kind"], "MERGED_OPEN");
    assert_eq!(detail["observations"][1]["kind"], "REOBSERVED_MERGED");
    assert_eq!(
        w.app.storage.publications_of(1).await.expect("pubs").len(),
        pubs_before
    );
}

fn rename_orders_manifest(manifest: &mut DiffManifest) {
    let oid = GitObjectId::new(GitHashAlgorithm::Sha1, &"a".repeat(40)).expect("oid");
    manifest.files = vec![FileChange {
        status: ChangeStatus::Renamed,
        old: Some(FileSide {
            path: "src/orders.rs".parse().expect("p"),
            mode: "100644".into(),
            oid: oid.clone(),
            content: ContentKind::Text,
            line_count: Some(1),
        }),
        new: Some(FileSide {
            path: "src/orders_v2.rs".parse().expect("p"),
            mode: "100644".into(),
            oid,
            content: ContentKind::Text,
            line_count: Some(1),
        }),
        similarity: Some(90),
        generated: false,
        generated_claim: false,
        hunks: Vec::new(),
        limitations: Vec::new(),
    }];
}

async fn assert_open_outcome(url: &str, id: i64, expected: &str) {
    let (_, d) = get(url, "reader", &format!("/v1/tracked-findings/{id}")).await;
    assert_eq!(d["summary"]["state"], "OPEN");
    assert_eq!(d["summary"]["last_check_outcome"], expected);
}

async fn merge_clean_pr(
    w: &World,
    number: u64,
    file: &str,
    versions: BTreeMap<String, u32>,
    edit_manifest: impl FnOnce(&mut DiffManifest),
    edit_result: impl FnOnce(&mut ReviewResult),
) {
    let file_owned = file.to_owned();
    let head = open_and_review_pr(
        w,
        number,
        file,
        &format!("pub fn f{number}() {{}}\n"),
        versions,
        edit_manifest,
        move |res, _| {
            res.scope_manifest.units = vec![unit_for(&file_owned)];
            res.findings.clear();
            edit_result(res);
        },
    )
    .await;
    merge_pr(
        w,
        number,
        &head,
        &format!("m{number}"),
        &format!("merge-{number}"),
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn conservative_reasons_block_resolution_with_visible_outcome() {
    let w = world(None).await;
    let url = listen(&w).await;
    let v1 = BTreeMap::from([("ORDER-01".to_owned(), 1)]);
    let v2 = BTreeMap::from([("ORDER-01".to_owned(), 2)]);

    let head20 = seed_single_rule_pr(
        &w,
        20,
        "src/orders.rs",
        "pub fn broken() {}\n",
        "fp-order",
        "Broken",
    )
    .await;
    merge_pr(&w, 20, &head20, "m20", "merge-20").await;
    let id = get(&url, "reader", "/v1/tracked-findings").await.1["items"][0]["id"]
        .as_i64()
        .expect("id");

    merge_clean_pr(&w, 21, "src/readme.rs", v1.clone(), |_| {}, |_| {}).await;
    assert_open_outcome(&url, id, "UNRELATED_CHANGE").await;

    merge_clean_pr(
        &w,
        22,
        "src/orders.rs",
        v1.clone(),
        |_| {},
        |res| {
            res.coverage = Coverage::Partial;
            res.obligations = vec![supported_obligation("ORDER-01", 1)];
        },
    )
    .await;
    assert_open_outcome(&url, id, "PARTIAL_REVIEW").await;

    merge_clean_pr(
        &w,
        23,
        "src/orders_v2.rs",
        v1,
        rename_orders_manifest,
        |res| {
            res.obligations = vec![supported_obligation("ORDER-01", 1)];
        },
    )
    .await;
    assert_open_outcome(&url, id, "AMBIGUOUS_RENAME").await;

    merge_clean_pr(
        &w,
        24,
        "src/orders.rs",
        v2,
        |_| {},
        |res| {
            res.obligations = vec![supported_obligation("ORDER-01", 2)];
        },
    )
    .await;
    assert_open_outcome(&url, id, "INCOMPATIBLE_RULE_VERSION").await;

    merge_clean_pr(
        &w,
        25,
        "src/orders.rs",
        BTreeMap::new(),
        |_| {},
        |res| {
            res.obligations.clear();
        },
    )
    .await;
    assert_open_outcome(&url, id, "MISSING_CHECK").await;
}

#[tokio::test(flavor = "current_thread")]
async fn provisional_fix_merge_closure_preserves_history_and_enforces_access_control() {
    let w = world(None).await;
    let url = listen(&w).await;
    let v1 = BTreeMap::from([("ORDER-01".to_owned(), 1)]);

    let head20 = seed_single_rule_pr(
        &w,
        20,
        "src/orders.rs",
        "pub fn broken() {}\n",
        "fp-order",
        "Broken",
    )
    .await;
    merge_pr(&w, 20, &head20, "m20", "merge-20").await;
    let id = get(&url, "reader", "/v1/tracked-findings").await.1["items"][0]["id"]
        .as_i64()
        .expect("id");
    let orig_rows = w.app.storage.findings_of(1).await.expect("orig");
    let orig_hist = w
        .app
        .storage
        .finding_history(orig_rows[0].id)
        .await
        .expect("hist");

    let head26 = open_and_review_pr(
        &w,
        26,
        "src/orders.rs",
        "pub fn fixed() {}\n",
        v1,
        |_| {},
        |res, _| {
            res.scope_manifest.units = vec![unit_for("src/orders.rs")];
            res.findings.clear();
            res.obligations = vec![supported_obligation("ORDER-01", 1)];
        },
    )
    .await;
    w.engine.lineage_once().await.expect("lineage");
    let (_, open_list) = get(&url, "reader", "/v1/tracked-findings").await;
    assert_eq!(open_list["counts"]["with_proposed_fix"], 1);
    assert_eq!(open_list["items"][0]["proposed_fix_change_number"], 26);

    advance(60);
    merge_pr(&w, 26, &head26, "m26", "merge-26").await;
    pr_webhook(&w, 26, "merge-26-dup", "closed", &head26, true).await;
    w.schedule(6).await;

    let (_, detail) = get(&url, "reader", &format!("/v1/tracked-findings/{id}")).await;
    assert_eq!(detail["summary"]["state"], "RESOLVED");
    assert_eq!(detail["summary"]["first_change_number"], 20);
    assert_eq!(detail["summary"]["resolved_change_number"], 26);
    assert_eq!(
        detail["observations"]
            .as_array()
            .expect("obs")
            .iter()
            .filter(|o| o["kind"] == "RESOLVED")
            .count(),
        1
    );
    assert_eq!(w.app.storage.findings_of(1).await.expect("orig"), orig_rows);
    assert_eq!(
        w.app
            .storage
            .finding_history(orig_rows[0].id)
            .await
            .expect("hist"),
        orig_hist
    );
    assert_eq!(
        get(&url, "outsider", "/v1/tracked-findings").await.1["items"],
        json!([])
    );
    assert_eq!(
        get(&url, "outsider", &format!("/v1/tracked-findings/{id}"))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        post(
            &url,
            "reader",
            "acc-1",
            &format!("/v1/tracked-findings/{id}/accept-risk"),
            json!({"reason": "nope"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
}

async fn store_project_review_supported(w: &World, v1: BTreeMap<String, u32>) -> RunId {
    let change = w.app.storage.change(1).await.expect("change");
    let proj_run = w
        .app
        .storage
        .begin_run(
            &change.partition,
            "project:main",
            &SourceSnapshotId(sha256(b"proj-snap")),
            &PolicySnapshotId(sha256(b"proj-pol")),
            now(),
        )
        .await
        .expect("begin project run");
    let oid = GitObjectId::new(GitHashAlgorithm::Sha1, &"c".repeat(40)).expect("oid");
    let snap = SourceSnapshot {
        schema_version: SchemaVersion,
        id: SourceSnapshotId(sha256(b"proj-snap")),
        repository: "o/r".into(),
        target_ref: Some("main".into()),
        target_tip: oid.clone(),
        diff_base: oid.clone(),
        head: oid,
        head_ref: Some("main".into()),
        head_kind: SnapshotHeadKind::Committed,
        comparison: ComparisonMode::MergeBase,
        project: Some(ProjectScope { paths: Vec::new() }),
        source_manifest_hash: sha256(b"src-manifest"),
        diff_manifest_hash: sha256(b"diff-manifest"),
        created_at: now(),
    };
    let s = &w.app.storage;
    s.put_artifact(
        &proj_run,
        "source_snapshot",
        ArtifactKind::SourceSnapshot,
        &snap,
        now(),
    )
    .await
    .expect("snap");
    s.put_artifact(
        &proj_run,
        "facts",
        ArtifactKind::Facts,
        &RunFacts::default(),
        now(),
    )
    .await
    .expect("facts");
    s.put_artifact(
        &proj_run,
        "rule_versions",
        ArtifactKind::PolicySnapshot,
        &RuleVersions {
            schema_version: SchemaVersion,
            rules: v1,
        },
        now(),
    )
    .await
    .expect("versions");
    let mut proj_res = fixture_result();
    proj_res.run_id = proj_run.id;
    proj_res.coverage = Coverage::CompleteForScope;
    proj_res.provenance.model_adapters = vec!["openai".into()];
    proj_res.scope_manifest.units = vec![unit_for("src/orders.rs")];
    proj_res.findings.clear();
    proj_res.obligations = vec![supported_obligation("ORDER-01", 1)];
    let digest = s
        .put_artifact(
            &proj_run,
            "review_result",
            ArtifactKind::ReviewResult,
            &proj_res,
            now(),
        )
        .await
        .expect("result");
    s.complete_run(&proj_run, &proj_res, &digest, now())
        .await
        .expect("complete");
    proj_run.id
}

#[tokio::test(flavor = "current_thread")]
async fn project_review_resolves_tracked_finding_and_accept_risk_is_distinct() {
    let w = world(None).await;
    let url = listen(&w).await;
    let v1 = BTreeMap::from([("ORDER-01".to_owned(), 1)]);

    let head30 = open_and_review_pr(
        &w,
        30,
        "src/orders.rs",
        "pub fn two() {}\n",
        v1.clone(),
        |_| {},
        |res, snap| {
            let tpl = res.findings[0].clone();
            res.scope_manifest.units = vec![unit_for("src/orders.rs")];
            res.findings = vec![
                make_rule_finding(
                    &tpl,
                    snap,
                    "src/orders.rs",
                    "fp-proj",
                    "ORDER-01",
                    "Fix via project",
                ),
                make_rule_finding(
                    &tpl,
                    snap,
                    "src/orders.rs",
                    "fp-risk",
                    "ORDER-01",
                    "Accept risk",
                ),
            ];
        },
    )
    .await;
    merge_pr(&w, 30, &head30, "m30", "merge-30").await;

    let (_, list) = get(&url, "reader", "/v1/tracked-findings").await;
    let items = list["items"].as_array().expect("items");
    let proj_id = items
        .iter()
        .find(|i| i["title"] == "Fix via project")
        .expect("proj")["id"]
        .as_i64()
        .expect("id");
    let risk_id = items
        .iter()
        .find(|i| i["title"] == "Accept risk")
        .expect("risk")["id"]
        .as_i64()
        .expect("id");

    let (st, accepted) = post(
        &url,
        "lead",
        "accept-risk-key-1",
        &format!("/v1/tracked-findings/{risk_id}/accept-risk"),
        json!({"reason": "accepted for legacy endpoint"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(accepted["state"], "ACCEPTED_RISK");
    assert_eq!(accepted["resolved_change_id"], Value::Null);

    let proj_run = store_project_review_supported(&w, v1).await;
    let repo = &w.app.storage.repositories("local").await.expect("repos")[0];
    let change = w.app.storage.change(1).await.expect("change");
    let resolved = w
        .engine
        .reconcile_project_review(
            "local",
            repo.id,
            &change.partition.access_scope,
            "main",
            proj_run,
            &[],
            now().as_second(),
        )
        .await
        .expect("reconcile project");
    assert_eq!(resolved, 1);

    let (_, final_list) = get(
        &url,
        "reader",
        "/v1/tracked-findings?target_branch=main&path=orders",
    )
    .await;
    assert_eq!(final_list["counts"]["resolved"], 1);
    assert_eq!(final_list["counts"]["accepted_risk"], 1);
    let (_, proj_detail) = get(&url, "reader", &format!("/v1/tracked-findings/{proj_id}")).await;
    assert_eq!(proj_detail["summary"]["state"], "RESOLVED");
    assert_eq!(
        proj_detail["summary"]["resolved_run_id"],
        proj_run.to_string()
    );
    assert_eq!(
        proj_detail["observations"]
            .as_array()
            .expect("obs")
            .last()
            .expect("last")["source_kind"],
        "PROJECT_REVIEW"
    );
}
