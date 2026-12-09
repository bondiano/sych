//! A summary over GitHub's comment limit on the GitHub fake: published as consecutive comments,
//! each with its own marker; a later shorter revision rewrites the parts it no longer needs, and
//! a lost reply on a later part is reconciled by its marker without a second comment.

mod fake_github;
mod world;

use fake_github::lock;
use world::{World, world};

/// `n` open questions of about 120 bytes each, numbered so each one is found exactly.
fn questions(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| format!("Question {i:05}: does the consumer of this event rely on the ordering the outbox gives it today?"))
        .collect()
}

/// The bot's summary comments, by id.
fn summaries(w: &World) -> Vec<(u64, String)> {
    lock(&w.fake)
        .comments
        .iter()
        .filter(|(_, (author, body))| {
            author == "sych[bot]" && body.starts_with("<!-- sych:summary:")
        })
        .map(|(id, (_, body))| (*id, body.clone()))
        .collect()
}

async fn review_with(w: &World, head: &str, n: usize) {
    world::commit_claimed_with(w, head, 0, b"policy", |r| {
        r.unresolved_questions = questions(n);
    })
    .await;
}

async fn rerun(w: &World, delivery: &str) {
    lock(&w.fake)
        .permissions
        .insert("dev".into(), "write".into());
    w.comment(delivery, "dev", "/sych rerun").await;
    w.schedule(1).await;
}

#[tokio::test(flavor = "current_thread")]
async fn an_oversized_summary_is_published_in_parts_and_a_shorter_one_retires_the_rest() {
    let w = world(None).await;
    let head = w.branch("src/b.rs");
    w.open_pull(&head, &w.base, false);
    w.pr_event("d-1", "opened", &head).await;
    w.schedule(6).await;
    review_with(&w, &head, 2_000).await;
    while w.engine.publish_once().await.expect("publish") {}

    let before = summaries(&w);
    let n = before.len();
    // About 196 kB of questions in parts of under 60 kB each, after the first.
    assert!((4..=6).contains(&n), "{n} parts");
    for (i, (_, body)) in before.iter().enumerate() {
        let marker = if i == 0 {
            "<!-- sych:summary:1 -->\n".to_owned()
        } else {
            format!("<!-- sych:summary:1:{} -->\n", i + 1)
        };
        assert!(body.starts_with(&marker), "part {}: {}", i + 1, &body[..60]);
        assert!(body.len() <= 60_000);
    }
    let all: String = before.iter().map(|(_, b)| b.as_str()).collect();
    assert!(
        questions(2_000)
            .iter()
            .all(|q| all.matches(q.as_str()).count() == 1)
    );

    // A rerun that needs fewer parts updates the comments in place and retires the rest.
    rerun(&w, "d-2").await;
    review_with(&w, &head, 700).await;
    while w.engine.publish_once().await.expect("publish") {}
    let after = summaries(&w);
    assert_eq!(
        after.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        before.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        "no new comment"
    );
    assert!(after[0].1.contains("700 more in the next comments"));
    let live = after
        .iter()
        .take_while(|(_, body)| !body.contains("no longer used"))
        .count();
    assert!((2..n).contains(&live), "{live} of {n} parts still used");
    let all: String = after[..live].iter().map(|(_, b)| b.as_str()).collect();
    assert!(
        questions(700)
            .iter()
            .all(|q| all.matches(q.as_str()).count() == 1)
    );
    assert!(after[live - 1].1.contains(&format!("part {live}/{live}")));
    for (_, body) in &after[live..] {
        assert!(body.contains("no longer used"), "{body}");
        assert!(!body.contains("Question "));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_lost_reply_on_a_later_part_is_reconciled_by_its_marker() {
    let w = world(None).await;
    let head = w.branch("src/b.rs");
    w.open_pull(&head, &w.base, false);
    w.pr_event("d-1", "opened", &head).await;
    w.schedule(6).await;
    review_with(&w, &head, 2_000).await;
    loop {
        // Only issue comments lose a reply: once the first part is out, the next one is part 2.
        if summaries(&w).len() == 1 {
            lock(&w.fake).lose_next_write_reply = true;
        }

        if !w.engine.publish_once().await.expect("publish") {
            break;
        }
    }
    let ops = w.app.storage.operations(1).await.expect("ops");
    let part2: Vec<&str> = ops
        .iter()
        .filter(|o| o.slot == "summary:2")
        .map(|o| o.state.as_str())
        .collect();
    assert_eq!(part2, ["UNCERTAIN"]);

    w.engine
        .reconcile_publications_once()
        .await
        .expect("reconcile");
    let ops = w.app.storage.operations(1).await.expect("ops");
    assert!(ops.iter().all(|o| o.state == "DELIVERED"), "{ops:?}");
    let creates = lock(&w.fake)
        .log
        .iter()
        .filter(|l| l.starts_with("POST /repos/o/r/issues/7/comments"))
        .count();
    assert_eq!(creates, summaries(&w).len(), "one CREATE per part");
}
