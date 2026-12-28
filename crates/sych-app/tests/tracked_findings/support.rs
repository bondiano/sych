//! End-to-end server, engine, and `/v1/tracked-findings` API tests covering all five acceptance
//! criteria of Issue #365.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use reqwest::StatusCode;
use serde_json::{Value, json};
use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_core::suggest::RuleVersions;
use sych_core::{
    Applicability, Candidate, CandidateId, CandidateOrigin, Coverage, DiffManifest, EvidenceId,
    Finding, FindingCategory, FindingId, Obligation, ObligationId, ObligationStatus,
    PolicySnapshot, PolicySnapshotId, PolicySource, RepoPath, ReviewResult, ReviewUnit,
    ReviewUnitId, RiskLevel, RunFacts, RunId, SchemaVersion, Severity, SourceSide,
    VerificationStatus, decode, derived_uuid, sha256,
};
use sych_storage::ArtifactKind;

use crate::fake_github::{lock, pull_json};
use crate::http::call;
use crate::world::{World, commit, git, now};

pub(crate) async fn get(url: &str, who: &str, path: &str) -> (StatusCode, Value) {
    call(url, "GET", path, Some(who), None, &Value::Null).await
}

pub(crate) async fn post(
    url: &str,
    who: &str,
    key: &str,
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    call(url, "POST", path, Some(who), Some(key), &body).await
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn set_pull(
    w: &World,
    number: u64,
    head: &str,
    base_ref: &str,
    state: &str,
    merged: bool,
    merge_commit_sha: Option<&str>,
    merged_at: Option<&str>,
) {
    let mut pr = pull_json(number, head, &w.base);
    pr["state"] = json!(state);
    pr["base"]["ref"] = json!(base_ref);
    pr["merged"] = json!(merged);
    if let Some(sha) = merge_commit_sha {
        pr["merge_commit_sha"] = json!(sha);
    }

    if let Some(at) = merged_at {
        pr["merged_at"] = json!(at);
    }

    lock(&w.fake).pulls.insert(number, pr);
}

pub(crate) async fn pr_webhook(
    w: &World,
    number: u64,
    delivery: &str,
    action: &str,
    head: &str,
    merged: bool,
) {
    let payload = json!({
        "action": action,
        "sender": {"login": "dev"},
        "installation": {"id": 9},
        "repository": {"id": 42, "full_name": "o/r"},
        "pull_request": {
            "number": number,
            "draft": false,
            "merged": merged,
            "head": {"sha": head, "repo": {"full_name": "o/r"}},
            "base": {"repo": {"full_name": "o/r"}}
        }
    });
    w.deliver(delivery, "pull_request", &payload).await;
}

pub(crate) fn commit_branch(w: &World, branch: &str, file: &str, content: &str) -> String {
    git(&w.origin, &["checkout", "-q", "-B", branch, &w.base]);
    let head = commit(&w.origin, file, content);
    git(&w.origin, &["checkout", "-q", "main"]);
    head
}

pub(crate) fn make_rule_finding(
    template: &Finding,
    snap: &LocalSnapshot,
    path: &str,
    fp_seed: &str,
    rule_id: &str,
    title: &str,
) -> Finding {
    let rp: RepoPath = path.parse().expect("path");
    let anchor = snap
        .code_ref(SourceSide::Head, &rp, 1, 1)
        .expect("code ref");
    let mut f = template.clone();
    f.id = FindingId::new_v7();
    f.fingerprint = sha256(fp_seed.as_bytes());
    f.category = FindingCategory::RuleViolation;
    f.rule_id = Some(rule_id.into());
    f.title = title.into();
    f.anchors = vec![anchor];
    f.scope = path.into();
    f
}

pub(crate) fn supported_obligation(rule_id: &str, version: u32) -> Obligation {
    Obligation {
        id: ObligationId(derived_uuid(&["ob", rule_id, &version.to_string()])),
        rule_id: rule_id.into(),
        rule_version: version,
        question: format!("{rule_id} satisfied?"),
        required: true,
        risk_level: RiskLevel::High,
        review_unit_ids: Vec::new(),
        code_refs: Vec::new(),
        applicability: Applicability::Applies,
        acceptance_criterion: "checked".into(),
        acceptable_evidence_kinds: Vec::new(),
        status: ObligationStatus::Supported,
        evidence_ids: vec![EvidenceId(derived_uuid(&["ev", rule_id]))],
        limitations: Vec::new(),
        waivers: Vec::new(),
        evaluation_mode: None,
    }
}

pub(crate) fn unit_for(path: &str) -> ReviewUnit {
    ReviewUnit {
        id: ReviewUnitId(derived_uuid(&["unit", path])),
        title: path.into(),
        paths: vec![path.parse().expect("path")],
        risk_hints: Vec::new(),
    }
}

pub(crate) fn fixture_result() -> ReviewResult {
    let text = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/core/v1/review-result.json"),
    )
    .expect("fixture");
    decode(&text).expect("result")
}

async fn store_review_artifacts(
    w: &World,
    run: &sych_storage::RunHandle,
    snap: &LocalSnapshot,
    policy: &PolicySnapshotId,
    manifest: &DiffManifest,
    rule_versions: BTreeMap<String, u32>,
) {
    let s = &w.app.storage;
    s.put_artifact(
        run,
        "diff_manifest",
        ArtifactKind::DiffManifest,
        manifest,
        now(),
    )
    .await
    .expect("manifest");
    s.put_artifact(
        run,
        "facts",
        ArtifactKind::Facts,
        &RunFacts::default(),
        now(),
    )
    .await
    .expect("facts");
    s.put_artifact(
        run,
        "source_snapshot",
        ArtifactKind::SourceSnapshot,
        &snap.snapshot,
        now(),
    )
    .await
    .expect("source snapshot");
    let policy_snapshot = PolicySnapshot {
        schema_version: SchemaVersion,
        id: policy.clone(),
        source: PolicySource::EngineDefaults,
        rules_hash: sha256(b"rules"),
        config_hash: sha256(b"config"),
        authorization_policy_version: 1,
        created_at: now(),
    };
    s.put_artifact(
        run,
        "policy_snapshot",
        ArtifactKind::PolicySnapshot,
        &policy_snapshot,
        now(),
    )
    .await
    .expect("policy snapshot");
    s.put_artifact(
        run,
        "rule_versions",
        ArtifactKind::PolicySnapshot,
        &RuleVersions {
            schema_version: SchemaVersion,
            rules: rule_versions,
        },
        now(),
    )
    .await
    .expect("rule versions");
}

async fn commit_custom(
    w: &World,
    head: &str,
    rule_versions: BTreeMap<String, u32>,
    edit_manifest: impl FnOnce(&mut DiffManifest),
    edit_result: impl FnOnce(&mut ReviewResult, &LocalSnapshot),
) -> RunId {
    let s = &w.app.storage;
    let c = s.claim("w", 60, now()).await.expect("claim").expect("job");
    let snap = LocalSnapshot::capture(&SnapshotRequest {
        repo: &w.origin,
        base: &w.base,
        head,
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snapshot");
    let policy = PolicySnapshotId(sha256(b"policy"));
    s.prepare_run(
        &c.fence,
        &c.run,
        &snap.snapshot.id,
        &policy,
        false,
        &json!({}),
        None,
        now(),
    )
    .await
    .expect("prepare");
    s.freeze(&c.fence, &c.run.id, &json!({}), now())
        .await
        .expect("freeze");
    let mut manifest = snap.manifest.clone();
    edit_manifest(&mut manifest);
    store_review_artifacts(w, &c.run, &snap, &policy, &manifest, rule_versions).await;

    let mut result = fixture_result();
    result.run_id = c.run.id;
    result.source_snapshot_id = snap.snapshot.id.clone();
    result.policy_snapshot_id = policy;
    result.coverage = Coverage::CompleteForScope;
    result.provenance.model_adapters = vec!["openai".into()];
    edit_result(&mut result, &snap);
    let digest = s
        .put_artifact(
            &c.run,
            "review_result",
            ArtifactKind::ReviewResult,
            &result,
            now(),
        )
        .await
        .expect("result");
    s.complete_run(&c.run, &result, &digest, now())
        .await
        .expect("complete");
    c.run.id
}

pub(crate) async fn open_and_review_pr(
    w: &World,
    number: u64,
    file: &str,
    content: &str,
    rule_versions: BTreeMap<String, u32>,
    edit_manifest: impl FnOnce(&mut DiffManifest),
    edit_result: impl FnOnce(&mut ReviewResult, &LocalSnapshot),
) -> String {
    let head = commit_branch(w, &format!("pr-{number}"), file, content);
    set_pull(w, number, &head, "main", "open", false, None, None);
    pr_webhook(w, number, &format!("open-{number}"), "opened", &head, false).await;
    w.schedule(6).await;
    commit_custom(w, &head, rule_versions, edit_manifest, edit_result).await;
    head
}

pub(crate) async fn merge_pr(w: &World, number: u64, head: &str, merge_sha: &str, delivery: &str) {
    set_pull(
        w,
        number,
        head,
        "main",
        "closed",
        true,
        Some(merge_sha),
        Some("2026-10-30T12:00:00Z"),
    );
    pr_webhook(w, number, delivery, "closed", head, true).await;
    w.schedule(6).await;
}

pub(crate) fn unresolved_candidate() -> Candidate {
    Candidate {
        id: CandidateId(derived_uuid(&["cand", "1"])),
        origin: CandidateOrigin::Model,
        category: FindingCategory::Defect,
        proposed_severity: Severity::High,
        claim: "unverified hypothesis".into(),
        causal_chain: Vec::new(),
        anchors: Vec::new(),
        consequences: Vec::new(),
        conditions: Vec::new(),
        refutation: String::new(),
        evidence_ids: Vec::new(),
        obligation_ids: Vec::new(),
        preference_ids: Vec::new(),
        verification_status: VerificationStatus::Unresolved,
        limitations: vec!["needs runtime proof".into()],
        verdicts: Vec::new(),
        provenance: None,
        cluster_id: None,
        supporters: Vec::new(),
        pre_filter: None,
        invariant: None,
    }
}

pub(crate) async fn seed_single_rule_pr(
    w: &World,
    number: u64,
    file: &str,
    content: &str,
    fp_seed: &str,
    title: &str,
) -> String {
    let v1 = BTreeMap::from([("ORDER-01".to_owned(), 1)]);
    let file_owned = file.to_owned();
    let fp_owned = fp_seed.to_owned();
    let title_owned = title.to_owned();
    open_and_review_pr(
        w,
        number,
        file,
        content,
        v1,
        |_| {},
        move |res, snap| {
            let tpl = res.findings[0].clone();
            res.scope_manifest.units = vec![unit_for(&file_owned)];
            res.findings = vec![make_rule_finding(
                &tpl,
                snap,
                &file_owned,
                &fp_owned,
                "ORDER-01",
                &title_owned,
            )];
        },
    )
    .await
}

pub(crate) async fn seed_mixed_pr10(w: &World) -> String {
    let v1 = BTreeMap::from([("ORDER-01".to_owned(), 1)]);
    let head = open_and_review_pr(
        w,
        10,
        "src/orders.rs",
        "pub fn o() {}\n",
        v1,
        |_| {},
        |res, snap| {
            let tpl = res.findings[0].clone();
            let mut nit =
                make_rule_finding(&tpl, snap, "src/orders.rs", "fp-nit", "ORDER-01", "Nit");
            nit.category = FindingCategory::Nit;
            res.scope_manifest.units = vec![unit_for("src/orders.rs")];
            res.findings = vec![
                make_rule_finding(
                    &tpl,
                    snap,
                    "src/orders.rs",
                    "fp-shared",
                    "ORDER-01",
                    "Missing guard",
                ),
                make_rule_finding(
                    &tpl,
                    snap,
                    "src/orders.rs",
                    "fp-dismissed",
                    "ORDER-01",
                    "FP",
                ),
                nit,
            ];
            res.unresolved_candidates.push(unresolved_candidate());
        },
    )
    .await;
    w.engine.lineage_once().await.expect("lineage");
    let fp_row = w
        .app
        .storage
        .findings_of(1)
        .await
        .expect("rows")
        .into_iter()
        .find(|f| f.fingerprint == sha256(b"fp-dismissed").to_string())
        .expect("fp row");
    w.engine
        .feedback(1, fp_row.id, "dev", "FALSE_POSITIVE", "finding", "guarded")
        .await
        .expect("dismiss");
    head
}
