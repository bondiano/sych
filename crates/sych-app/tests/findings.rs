//! Finding lifecycle on the server: lineage after each committed revision,
//! feedback and waivers only from actors with the needed repository permission, and a
//! dismissal that keeps its author and survives later revisions.

use sych_app::server::findings::Refused;
use sych_core::Timestamp;
use sych_core::analysis::{HistoryRole, PriorRevisionContext, with_prior_revision};
use sych_core::config::RuleException;
use sych_core::model::{DataBlock, Prompt};
use sych_core::publication::dismiss;
use sych_core::{Lifecycle, Redactor, canonical_sha256};

mod fake_github;
mod world;

use fake_github::lock;
use world::database::inspect;
use world::{commit_result, world};

#[tokio::test(flavor = "current_thread")]
async fn feedback_dismisses_with_its_author_and_a_later_revision_does_not_reopen() {
    let w = world(None).await;
    let head = commit_result(&w, 1).await;
    assert_eq!(w.engine.lineage_once().await.expect("lineage"), 1);
    let findings = w.app.storage.findings_of(1).await.expect("findings");
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].state, "OPEN");
    let id = findings[0].id;

    let refused = w
        .engine
        .feedback(1, id, "stranger", "FALSE_POSITIVE", "finding", "nope")
        .await;
    assert!(
        matches!(refused, Err(Refused::Permission { .. })),
        "{refused:?}"
    );
    lock(&w.fake)
        .permissions
        .insert("dev".into(), "write".into());
    w.engine
        .feedback(
            1,
            id,
            "dev",
            "FALSE_POSITIVE",
            "finding",
            "the guard is in the caller",
        )
        .await
        .expect("feedback");
    let history = w.app.storage.finding_history(id).await.expect("history");
    assert_eq!(
        history.last().expect("event"),
        &(
            "DISMISSED".to_owned(),
            "FALSE_POSITIVE: the guard is in the caller".to_owned(),
            Some("dev".to_owned())
        )
    );

    // A rerun finds it again; it stays dismissed and the history is not rewritten.
    w.comment("d-9", "dev", "/sych rerun").await;
    w.schedule(1).await;
    world::commit_claimed(&w, &head, 1).await;
    w.engine.lineage_once().await.expect("lineage");
    let again = w.app.storage.findings_of(1).await.expect("findings");
    assert_eq!((again.len(), again[0].state.as_str()), (1, "DISMISSED"));
    assert_eq!(
        w.app
            .storage
            .finding_history(id)
            .await
            .expect("history")
            .len(),
        history.len()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn only_a_maintainer_waives_and_the_waiver_is_scoped_and_dated() {
    let w = world(None).await;
    commit_result(&w, 1).await;
    let waiver = |author: &str| RuleException {
        paths: vec!["src/**".into()],
        reason: "migration window".into(),
        owner: "backend".into(),
        author: author.into(),
        expires_at: Some(Timestamp::from_second(world::T0 + 86_400).expect("time")),
        until: None,
    };
    lock(&w.fake)
        .permissions
        .insert("dev".into(), "write".into());
    lock(&w.fake)
        .permissions
        .insert("lead".into(), "maintain".into());
    let refused = w.engine.waive(1, "EFFECT-01", &waiver("dev")).await;
    assert!(
        matches!(refused, Err(Refused::Permission { .. })),
        "{refused:?}"
    );
    w.engine
        .waive(1, "EFFECT-01", &waiver("lead"))
        .await
        .expect("waive");
    let active = w
        .app
        .storage
        .active_waivers(1, world::T0)
        .await
        .expect("active");
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].rule_id, "EFFECT-01");
    let expired = w
        .app
        .storage
        .active_waivers(1, world::T0 + 86_401)
        .await
        .expect("active");
    assert!(expired.is_empty(), "an expired waiver is not in force");
}

/// `/sych dismiss N reason` dismisses the summary's problem N as a false positive: the summary is
/// rendered again without it, and a later revision that finds it again does not publish it. A
/// line naming no problem is refused and logged.
#[tokio::test(flavor = "current_thread")]
async fn a_dismiss_command_hides_the_problem_from_this_and_later_summaries() {
    let w = world(None).await;
    let head = commit_result(&w, 2).await;
    while w.engine.publish_once().await.expect("publish") {}
    let titles = |w: &world::World| {
        let summary = lock(&w.fake).comments[&1].1.clone();
        ["Defect 0", "Defect 1"].map(|t| summary.contains(&format!(": {t}\n")))
    };
    assert_eq!(titles(&w), [true, true]);

    lock(&w.fake)
        .permissions
        .insert("dev".into(), "write".into());
    w.comment(
        "d-8",
        "dev",
        "/sych dismiss 1 the guard is in the caller\n/sych dismiss 9 no such",
    )
    .await;
    w.schedule(1).await;
    let rows = w.app.storage.findings_of(1).await.expect("findings");
    let dismissed: Vec<_> = rows.iter().filter(|r| r.state == "DISMISSED").collect();
    assert_eq!(dismissed.len(), 1, "{rows:?}");
    let shown = titles(&w);
    assert_eq!(shown.iter().filter(|s| **s).count(), 1, "{shown:?}");
    // The hidden title is the dismissed finding's: `Defect i` has the fingerprint of `f{i}`.
    let hidden = shown.iter().position(|s| !s).expect("one hidden");
    let fingerprint = sych_core::sha256(format!("f{hidden}").as_bytes()).to_string();
    assert_eq!(dismissed[0].fingerprint, fingerprint);
    let events = w.events().await;
    assert_eq!(
        events.iter().filter(|e| *e == "DISMISS_REFUSED").count(),
        1,
        "{events:?}"
    );
    assert!(
        events.contains(&"SUMMARY_REFRESHED".to_owned()),
        "{events:?}"
    );

    // A rerun finds both again; the dismissed one stays out of the new summary.
    w.comment("d-9", "dev", "/sych rerun").await;
    w.schedule(1).await;
    world::commit_claimed(&w, &head, 2).await;
    while w.engine.publish_once().await.expect("publish") {}
    assert_eq!(titles(&w), shown);
    // From that revision on, its inline comment says it is no longer reported; the other stays.
    let notes = (lock(&w.fake).review_comments.values())
        .filter(|c| {
            c["body"]
                .as_str()
                .is_some_and(|b| b.contains("<!-- sych:resolved -->"))
        })
        .count();
    assert_eq!(notes, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn reworded_shifted_dismissed_finding_stays_hidden_and_is_not_duplicated() {
    let w = world(None).await;
    let head = w.branch("src/b.rs");
    w.open_pull(&head, &w.base, false);
    w.pr_event("d-1", "opened", &head).await;
    w.schedule(6).await;
    world::commit_claimed_with(&w, &head, 1, b"policy", |result| {
        let f = &mut result.findings[0];
        f.category = sych_core::FindingCategory::Defect;
        f.rule_id = None;
        f.title = "ORM-only repository without SQL targets skipped".into();
        f.explanation = "collect returns empty when no SQL targets exist".into();
        f.fingerprint = sych_core::sha256(b"rev1-orm-only");
    })
    .await;
    while w.engine.publish_once().await.expect("publish") {}
    assert!(
        lock(&w.fake).comments[&1]
            .1
            .contains("ORM-only repository without SQL targets skipped")
    );

    lock(&w.fake)
        .permissions
        .insert("dev".into(), "write".into());
    w.comment("d-2", "dev", "/sych dismiss 1 intentional ORM-only design")
        .await;
    w.schedule(1).await;

    let dismissed = w
        .app
        .storage
        .dismissed_findings(1)
        .await
        .expect("dismissed");
    assert_eq!(dismissed.len(), 1);
    assert_eq!(dismissed[0].start_line, Some(1));
    assert_eq!(dismissed[0].end_line, Some(1));
    assert_eq!(
        dismissed[0].rationale.as_deref(),
        Some("intentional ORM-only design")
    );
    let change = w.app.storage.change(1).await.expect("change");
    let latest = w
        .app
        .storage
        .latest_completed_result(&change.partition.tenant_id, 1)
        .await
        .expect("latest")
        .expect("latest completed result");
    assert_eq!(
        latest.findings[0].title,
        "ORM-only repository without SQL targets skipped"
    );

    // Rerun emits the same issue with a new fingerprint, shifted lines and reworded title.
    w.comment("d-3", "dev", "/sych rerun").await;
    w.schedule(1).await;
    world::commit_claimed_with(&w, &head, 1, b"policy", |result| {
        let f = &mut result.findings[0];
        f.category = sych_core::FindingCategory::Defect;
        f.rule_id = None;
        f.title = "ORM-only repo with no SQL target skipped".into();
        f.explanation = "collect skips runs when no SQL targets are configured".into();
        f.anchors[0].start_line = 4;
        f.anchors[0].end_line = 6;
        f.fingerprint = sych_core::sha256(b"rev2-reworded-shifted");
    })
    .await;
    w.engine.lineage_once().await.expect("lineage");
    while w.engine.publish_once().await.expect("publish") {}

    let rows = w.app.storage.findings_of(1).await.expect("findings");
    assert_eq!(rows.len(), 1, "reworded duplicate must not open a new row");
    assert_eq!(rows[0].state, "DISMISSED");
    let summary = lock(&w.fake).comments[&1].1.clone();
    assert!(
        !summary.contains("ORM-only repo with no SQL target skipped"),
        "dismissed finding re-raised in summary:\n{summary}"
    );
    let notes = (lock(&w.fake).review_comments.values())
        .filter(|c| {
            c["body"]
                .as_str()
                .is_some_and(|b| b.contains("<!-- sych:resolved -->"))
        })
        .count();
    assert_eq!(notes, 1);
}

/// A merged change's false-positive dismissal reaches the review of another change of the
/// repository as low-trust prompt data on the same file, and only there; it never dismisses or
/// unblocks that change's own finding. `WONT_FIX` does not cross changes, an open change's
/// dismissal does not either, and after 30 days it is forgotten.
#[tokio::test(flavor = "current_thread")]
async fn a_merged_changes_false_positive_is_remembered_by_the_next_change_but_never_suppresses() {
    let w = world(None).await;
    commit_result(&w, 2).await;
    w.engine.lineage_once().await.expect("lineage");
    let rows = w.app.storage.findings_of(1).await.expect("findings");
    lock(&w.fake)
        .permissions
        .insert("dev".into(), "write".into());
    for (row, judgement, why) in [
        (&rows[0], "FALSE_POSITIVE", "the guard is in the caller"),
        (&rows[1], "WONT_FIX", "later"),
    ] {
        (w.engine)
            .feedback(1, row.id, "dev", judgement, "finding", why)
            .await
            .expect("feedback");
    }
    // Another pull request of the same repository.
    let pool = inspect(w.dir.config()).await;
    sqlx::query(
        "INSERT INTO changes (tenant_id, access_scope, change_key, desired_generation,
             repository_id, external_number, scm_state)
         SELECT tenant_id, access_scope, 'next', 1, repository_id, 8, 'OPEN'
         FROM changes WHERE id = 1",
    )
    .execute(&pool)
    .await
    .expect("change 2");
    let tenant = w
        .app
        .storage
        .change(1)
        .await
        .expect("change")
        .partition
        .tenant_id;
    let open = w.engine.prior_revision(&tenant, 2).await.expect("prior");
    assert_eq!(
        open,
        PriorRevisionContext::default(),
        "change 1 is still open"
    );

    sqlx::query("UPDATE changes SET scm_state = 'MERGED' WHERE id = 1")
        .execute(&pool)
        .await
        .expect("merge");
    let prior = w.engine.prior_revision(&tenant, 2).await.expect("prior");
    assert!(prior.dismissed_findings.is_empty() && prior.prior_findings.is_empty());
    assert_eq!(prior.repository_dismissals.len(), 1, "{prior:?}");
    let remembered = &prior.repository_dismissals[0];
    assert_eq!(
        (remembered.title.as_str(), remembered.path.as_deref()),
        ("Defect 0", Some("src/b.rs"))
    );

    // The reviewer and the verifier of a unit on that file see the rationale; another unit's
    // prompt is the same as without it.
    let prompt = Prompt {
        template: "t@1".into(),
        role: "r".into(),
        output_contract: "c".into(),
        rules: Vec::new(),
        task: "task".into(),
        data: vec![DataBlock {
            label: "ref-1".into(),
            content: "code".into(),
        }],
    };
    for role in [HistoryRole::Reviewer, HistoryRole::Verifier] {
        let seen = with_prior_revision(prompt.clone(), &prior, &["src/b.rs"], &[], role);
        assert!(
            seen.data[1]
                .content
                .contains("Defect 0 | rationale: the guard is in the caller"),
            "{seen:?}"
        );
    }
    let hash = |p: &Prompt| canonical_sha256(&p.messages(Redactor::builtin())).expect("hash");
    let other = with_prior_revision(
        prompt.clone(),
        &prior,
        &["src/c.rs"],
        &[],
        HistoryRole::Reviewer,
    );
    assert_eq!(hash(&other), hash(&prompt));

    // Publication reads only the change's own dismissals: change 1's would hide its finding,
    // change 2's (none) leave the same finding open and blocking.
    let mut result = w.result(0).await;
    result.blocked_by = result.findings.iter().map(|f| f.id).collect();
    let mut own = result.clone();
    dismiss(
        &mut own,
        &w.app.storage.dismissed_findings(1).await.expect("own"),
    );
    assert_eq!(own.findings[0].lifecycle, Lifecycle::Dismissed);
    let mut next = result.clone();
    dismiss(
        &mut next,
        &w.app.storage.dismissed_findings(2).await.expect("next"),
    );
    assert_eq!(next, result);

    world::advance(31 * 86_400);
    let later = w.engine.prior_revision(&tenant, 2).await.expect("prior");
    assert_eq!(later.repository_dismissals, []);
}
