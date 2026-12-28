//! End-to-end integration tests for `#364`: explaining revised earlier Sych advice and
//! regressions caused by applying earlier advice, with strict link validation, stale-dismissal
//! safety, replay idempotency, and prompt-hash preservation.

mod helpers;

use std::slice;
use std::sync::Arc;

use helpers::{
    VerdictSpec, draft, head_anchor, init_repo, rev1_outage_prior, reversal_and_bad_id_prior, rule,
    run_with_prior, scripted, verdict,
};
use serde_json::json;
use sych_app::quality::scripted_provider::ScriptedProvider;
use sych_app::{handoff, render, report_view};
use sych_core::analysis::{
    Context, HistoryRole, PriorRevisionContext, prompts, with_prior_revision,
};
use sych_core::handoff::bundle_brief;
use sych_core::publication::{
    DismissedFinding, SummaryContext, dismiss, inline_body, plan, render_summary,
};
use sych_core::{
    FindingCategory, Lifecycle, Redactor, ReviewLanguage, RevisionContinuityCounts,
    RevisionRelation, Support, sha256,
};

fn paired_outage_provider() -> Arc<ScriptedProvider> {
    let view_a = [head_anchor("src/catalog.rs", 1, 3)];
    let view_v = [head_anchor("src/catalog.rs", 5, 7)];
    let sync_a = [
        head_anchor("src/catalog.rs", 1, 3),
        head_anchor("src/catalog.rs", 5, 8),
    ];
    let unrelated = json!({
        "relation": "UNRELATED",
        "prior_suggestion_id": null,
        "reason": "Harmless in read-only view."
    });
    let regression = json!({
        "relation": "ADVICE_REGRESSION",
        "prior_suggestion_id": "rev1-outage-empty",
        "reason": "Applying rev 1 empty-list fallback feeds sync_store's store.retain deletion loop."
    });
    scripted(vec![
        rule(
            "discovery",
            &["render_view"],
            json!({
                "candidates": [draft(
                    "DEFECT",
                    "MEDIUM",
                    "Empty list fallback renders zero items on outage",
                    "empty read-only view",
                    &view_a,
                )],
                "context_requests": [],
                "unresolved_questions": []
            }),
        ),
        rule(
            "candidate_verdicts",
            &["render_view", "rev1-outage-empty"],
            json!({
                "verdicts": [verdict(&VerdictSpec {
                    candidate_id: "cand-1",
                    decision: "REJECTED",
                    category: "DEFECT",
                    severity: "MEDIUM",
                    support: "SEMANTIC_ARGUMENT",
                    title: "Read-only view safely shows empty list",
                    explanation: "render_view performs no destructive deletion.",
                    anchors: &view_v,
                    prior_advice: &unrelated,
                })],
                "context_requests": []
            }),
        ),
        rule(
            "discovery",
            &["sync_store"],
            json!({
                "candidates": [draft(
                    "DEFECT",
                    "HIGH",
                    "Empty list fallback wipes all entries in sync_store",
                    "deletes all stored entries on outage",
                    &sync_a,
                )],
                "context_requests": [],
                "unresolved_questions": []
            }),
        ),
        rule(
            "candidate_verdicts",
            &["sync_store", "rev1-outage-empty"],
            json!({
                "verdicts": [verdict(&VerdictSpec {
                    candidate_id: "cand-1",
                    decision: "CONFIRMED",
                    category: "DEFECT",
                    severity: "HIGH",
                    support: "STATIC_TRACE",
                    title: "Empty-list fallback deletes persisted rows in sync_store",
                    explanation: "fetch_sync returns Vec::new() on err and sync_store calls store.retain, wiping all rows.",
                    anchors: &sync_a,
                    prior_advice: &regression,
                })],
                "context_requests": []
            }),
        ),
    ])
}

#[test]
fn paired_outage_fallback_links_regression_only_on_destructive_sync_job() {
    let (view_repo, view_base, view_head) = init_repo(
        &[(
            "src/catalog.rs",
            "pub fn fetch_view(err: bool) -> Result<Vec<String>, ()> {\n    if err { return Err(()); }\n    Ok(vec![\"a\".into()])\n}\n",
        )],
        &[(
            "src/catalog.rs",
            "pub fn fetch_view(err: bool) -> Vec<String> {\n    if err { return Vec::new(); }\n    vec![\"a\".into()]\n}\npub fn render_view(err: bool) -> usize {\n    fetch_view(err).len()\n}\n",
        )],
    );
    let (sync_repo, sync_base, sync_head) = init_repo(
        &[(
            "src/catalog.rs",
            "pub fn fetch_sync(err: bool) -> Result<Vec<String>, ()> {\n    if err { return Err(()); }\n    Ok(vec![\"a\".into()])\n}\n",
        )],
        &[(
            "src/catalog.rs",
            "pub fn fetch_sync(err: bool) -> Vec<String> {\n    if err { return Vec::new(); }\n    vec![\"a\".into()]\n}\npub fn sync_store(store: &mut Vec<String>, err: bool) {\n    let live = fetch_sync(err);\n    store.retain(|id| live.contains(id));\n}\n",
        )],
    );
    let provider = paired_outage_provider();

    let view_rep = run_with_prior(
        view_repo.path(),
        &view_base,
        &view_head,
        rev1_outage_prior(),
        provider.clone(),
    );
    assert_eq!(view_rep.review_result.findings.len(), 0);
    assert_eq!(view_rep.review_result.revision_continuity, None);

    let sync_rep = run_with_prior(
        sync_repo.path(),
        &sync_base,
        &sync_head,
        rev1_outage_prior(),
        provider,
    );
    assert_eq!(sync_rep.review_result.findings.len(), 1);
    let finding = &sync_rep.review_result.findings[0];
    let link = finding.revision_link.as_ref().expect("revision_link");
    assert_eq!(link.relation, RevisionRelation::AdviceRegression);
    assert_eq!(link.prior_review_revision, Some(1));
    assert_eq!(link.prior_comment_id.as_deref(), Some("41001"));
    assert_eq!(
        link.prior_comment_url.as_deref(),
        Some("https://github.com/acme/store/pull/42#discussion_r41001")
    );
    let counts = sync_rep
        .review_result
        .revision_continuity
        .as_ref()
        .expect("counts");
    assert_eq!(counts.confirmed_advice_regressions, 1);
    assert_eq!(counts.advice_revisions, 0);

    let inline = inline_body(finding, ReviewLanguage::En);
    assert!(inline.contains("Regression from earlier suggestion"));
    assert!(inline.contains("rev 1"));
    assert!(inline.contains("discussion_r41001"));
    let summary = render_summary(
        &sync_rep.review_result,
        &[],
        &SummaryContext {
            marker: "<!-- sych -->",
            repo: Some("acme/store"),
            head_sha: &sync_head,
            base_sha: &sync_base,
            result_url: None,
            duration_seconds: Some(1),
            earlier: &[],
        },
    );
    assert!(summary.contains("Earlier advice continuity"));
    assert!(summary.contains("1 confirmed regression(s) from applied advice"));
    let (view, _) = report_view::build(&sync_rep, sync_repo.path(), Redactor::builtin());
    let md = render::markdown(&sync_rep, &view);
    assert!(md.contains("ADVICE_REGRESSION"));
    let brief = bundle_brief(&sync_rep.review_result, &view);
    let brief_md = handoff::markdown(&brief);
    assert!(brief_md.contains("Prior advice (ADVICE_REGRESSION"));
    assert!(brief_md.contains("discussion_r41001"));
}

fn reversal_and_bad_id_provider() -> Arc<ScriptedProvider> {
    let line1 = [head_anchor("src/cache.rs", 1, 1)];
    let line2 = [head_anchor("src/cache.rs", 2, 2)];
    let grounded = json!({
        "relation": "ADVICE_REVISION",
        "prior_suggestion_id": "rev1-ttl",
        "reason": "HEAD now mixes ACL state into this cache, invalidating rev 1's 300s TTL."
    });
    let ungrounded = json!({
        "relation": "ADVICE_REVISION",
        "prior_suggestion_id": "rev1-ttl",
        "reason": "   "
    });
    let ambiguous = json!({
        "relation": "ADVICE_REGRESSION",
        "prior_suggestion_id": "dup-id",
        "reason": "Claims ambiguous suggestion id."
    });
    scripted(vec![
        rule(
            "discovery",
            &["allow_admin"],
            json!({
                "candidates": [
                    draft(
                        "IMPROVEMENT",
                        "LOW",
                        "Lower TTL now that ACL checks share cache",
                        "stale ACL",
                        &line1,
                    ),
                    draft(
                        "IMPROVEMENT",
                        "LOW",
                        "Undo TTL without concrete reason",
                        "none",
                        &line1,
                    ),
                    draft(
                        "DEFECT",
                        "MEDIUM",
                        "allow_admin permits non-admin roles",
                        "privilege escalation",
                        &line2,
                    ),
                ],
                "context_requests": [],
                "unresolved_questions": []
            }),
        ),
        rule(
            "candidate_verdicts",
            &["rev1-ttl"],
            json!({
                "verdicts": [
                    verdict(&VerdictSpec {
                        candidate_id: "cand-1",
                        decision: "CONFIRMED",
                        category: "IMPROVEMENT",
                        severity: "LOW",
                        support: "SEMANTIC_ARGUMENT",
                        title: "Lower TTL for ACL entries",
                        explanation: "ACL checks now depend on this cache.",
                        anchors: &line1,
                        prior_advice: &grounded,
                    }),
                    verdict(&VerdictSpec {
                        candidate_id: "cand-2",
                        decision: "CONFIRMED",
                        category: "IMPROVEMENT",
                        severity: "LOW",
                        support: "SEMANTIC_ARGUMENT",
                        title: "Revert TTL arbitrarily",
                        explanation: "Prefer 60s.",
                        anchors: &line1,
                        prior_advice: &ungrounded,
                    }),
                    verdict(&VerdictSpec {
                        candidate_id: "cand-3",
                        decision: "CONFIRMED",
                        category: "DEFECT",
                        severity: "MEDIUM",
                        support: "SEMANTIC_ARGUMENT",
                        title: "allow_admin permits non-admin roles",
                        explanation: "role != banned authorizes guest users.",
                        anchors: &line2,
                        prior_advice: &ambiguous,
                    }),
                ],
                "context_requests": []
            }),
        ),
    ])
}

#[test]
fn grounded_reversal_accepted_ungrounded_rejected_and_bad_ids_keep_verified_defect() {
    let (repo, base, head) = init_repo(
        &[("src/cache.rs", "pub const TTL: u64 = 60;\n")],
        &[(
            "src/cache.rs",
            "pub const TTL: u64 = 300;\npub fn allow_admin(role: &str) -> bool { role != \"banned\" }\n",
        )],
    );

    let rep = run_with_prior(
        repo.path(),
        &base,
        &head,
        reversal_and_bad_id_prior(),
        reversal_and_bad_id_provider(),
    );
    // cand-1 confirmed with ADVICE_REVISION; cand-2 rejected (empty reason);
    // cand-3 confirmed UNLINKED (ambiguous dup-id dropped, independently verified defect kept!).
    assert_eq!(rep.review_result.findings.len(), 2);
    let rev_f = rep
        .review_result
        .findings
        .iter()
        .find(|f| f.title.contains("Lower TTL"))
        .expect("revised finding");
    assert_eq!(
        rev_f.revision_link.as_ref().map(|l| l.relation),
        Some(RevisionRelation::AdviceRevision)
    );
    let auth_f = rep
        .review_result
        .findings
        .iter()
        .find(|f| f.title.contains("allow_admin"))
        .expect("verified defect kept despite bad link");
    assert_eq!(auth_f.revision_link, None);
    let counts = rep
        .review_result
        .revision_continuity
        .as_ref()
        .expect("counts");
    assert_eq!(counts.advice_revisions, 1);
    assert_eq!(counts.confirmed_advice_regressions, 0);
    assert_eq!(counts.unlinked_prior_claims, 1);
}

fn stale_dismissal_provider() -> Arc<ScriptedProvider> {
    let anchors = [
        head_anchor("src/sync.rs", 1, 1),
        head_anchor("src/sync.rs", 2, 2),
    ];
    let regression = json!({
        "relation": "ADVICE_REGRESSION",
        "prior_suggestion_id": "rev1-outage-empty",
        "reason": "Traced deletion loop triggered by rev 1 fallback."
    });
    scripted(vec![
        rule(
            "discovery",
            &["sync_store"],
            json!({
                "candidates": [draft(
                    "DEFECT",
                    "HIGH",
                    "Empty list fallback wipes rows in sync_store",
                    "deletes rows",
                    &anchors,
                )],
                "context_requests": [],
                "unresolved_questions": []
            }),
        ),
        rule(
            "candidate_verdicts",
            &["sync_store"],
            json!({
                "verdicts": [verdict(&VerdictSpec {
                    candidate_id: "cand-1",
                    decision: "CONFIRMED",
                    category: "DEFECT",
                    severity: "HIGH",
                    support: "STATIC_TRACE",
                    title: "Empty list fallback wipes rows in sync_store",
                    explanation: "store.retain deletes every entry when fetch_sync returns empty.",
                    anchors: &anchors,
                    prior_advice: &regression,
                })],
                "context_requests": []
            }),
        ),
    ])
}

#[test]
fn stale_dismissal_cannot_hide_new_regression_and_replay_creates_no_duplicates() {
    let (repo, base, head) = init_repo(
        &[("src/sync.rs", "pub fn run() {}\n")],
        &[(
            "src/sync.rs",
            "pub fn fetch_sync(err: bool) -> Vec<i32> { if err { vec![] } else { vec![1] } }\n\
             pub fn sync_store(s: &mut Vec<i32>, err: bool) { let l = fetch_sync(err); s.retain(|x| l.contains(x)); }\n",
        )],
    );
    let mut prior = rev1_outage_prior();
    prior.prior_findings[0].path = "src/sync.rs".into();

    let mut rep = run_with_prior(repo.path(), &base, &head, prior, stale_dismissal_provider());
    let fp = rep.review_result.findings[0].fingerprint.to_string();

    // Stale nearby dismissal on a DIFFERENT fingerprint must NOT hide the traced AdviceRegression.
    let stale_dismissal = DismissedFinding {
        fingerprint: sha256(b"old-rev1-theoretical-fp").to_string(),
        category: FindingCategory::Defect,
        rule_id: None,
        path: Some("src/sync.rs".into()),
        start_line: Some(1),
        end_line: Some(2),
        title: Some("Empty list fallback wipes rows in sync_store".into()),
        rationale: Some("not destructive in rev 1".into()),
    };
    dismiss(&mut rep.review_result, &[stale_dismissal]);
    assert_eq!(rep.review_result.findings[0].lifecycle, Lifecycle::Open);

    // Nor can a stale dismissal hide an ExecutedCounterexample on a changed fingerprint.
    let mut executed = rep.review_result.findings[0].clone();
    executed.revision_link = None;
    executed.support = Support::ExecutedCounterexample;
    let mut exec_res = rep.review_result.clone();
    exec_res.findings = vec![executed];
    dismiss(
        &mut exec_res,
        &[DismissedFinding {
            fingerprint: sha256(b"old-exec-fp").to_string(),
            category: FindingCategory::Defect,
            rule_id: None,
            path: Some("src/sync.rs".into()),
            start_line: Some(1),
            end_line: Some(2),
            title: Some("Empty list fallback wipes rows in sync_store".into()),
            rationale: Some("stale".into()),
        }],
    );
    assert_eq!(exec_res.findings[0].lifecycle, Lifecycle::Open);

    // Repeated inline publication & replay creates 0 duplicate comments and identical counts.
    let counts_before = rep.review_result.revision_continuity.clone();
    let counts_replay = RevisionContinuityCounts::from_findings_auto(&rep.review_result.findings);
    assert_eq!(counts_before, counts_replay);

    let planned_first = plan(
        &rep.review_result,
        rep.diff_manifest.as_ref().expect("manifest"),
        &[],
        &[],
        true,
    );
    let planned_repeat = plan(
        &rep.review_result,
        rep.diff_manifest.as_ref().expect("manifest"),
        slice::from_ref(&fp),
        &[],
        true,
    );
    assert!(!planned_first[0].already_inline);
    assert!(
        planned_repeat[0].already_inline,
        "repeated finding fingerprint must not be queued as a new inline comment"
    );
}

#[test]
fn reviews_without_relevant_history_retain_identical_prompt_hashes() {
    let base_prompt = prompts::verify(&Context::new(ReviewLanguage::En), &[], &[], &[]);
    let base_hash = sha256(
        serde_json::to_string(&base_prompt.messages(Redactor::builtin()))
            .expect("json")
            .as_bytes(),
    );

    let empty = with_prior_revision(
        base_prompt.clone(),
        &PriorRevisionContext::default(),
        &["src/unrelated.rs"],
        &[],
        HistoryRole::Verifier,
    );
    let unrelated = with_prior_revision(
        base_prompt.clone(),
        &rev1_outage_prior(),
        &["src/unrelated.rs"],
        &[],
        HistoryRole::Verifier,
    );

    assert_eq!(empty, base_prompt);
    assert_eq!(unrelated, base_prompt);
    assert_eq!(
        sha256(
            serde_json::to_string(&unrelated.messages(Redactor::builtin()))
                .expect("json")
                .as_bytes()
        ),
        base_hash
    );
}

#[test]
fn revision_continuity_stage_rejects_replay_flag() {
    use std::path::Path;
    use std::process::Command;

    let out = Command::new(env!("CARGO_BIN_EXE_sych"))
        .args([
            "eval",
            "measure",
            "--suite",
            "eval/quality/dev",
            "--stage",
            "revision-continuity",
            "--provider-script",
            "eval/quality/stages/scripted-pr-revision-continuity-v1.json",
            "--replay",
            "eval/quality/stages/baseline-pr-revision-continuity-v1.json",
        ])
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .output()
        .expect("run sych eval measure");
    assert!(
        !out.status.success(),
        "expected --replay with --stage revision-continuity to fail"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("--replay is not used by --stage revision-continuity"),
        "unexpected stderr: {stderr}"
    );
}
