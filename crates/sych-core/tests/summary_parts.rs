//! A summary over GitHub's comment limit is split across consecutive comments: the first keeps
//! the header, every problem and the footer, the later ones carry every folded entry once, in
//! order, each comment under the limit.

use std::fs;
use std::path::Path;

use sych_core::publication::{
    SummaryContext, render_summary, render_summary_parts, summary_part_gone,
};
use sych_core::{FindingCategory, ReviewLanguage, ReviewResult, decode, sha256};

/// The publication limit of one comment (`MAX_BODY`), under GitHub's 65 536 characters.
const LIMIT: usize = 60_000;

fn result() -> ReviewResult {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/core/v1/review-result.json");
    decode(&fs::read_to_string(path).expect("read")).expect("result")
}

fn ctx() -> SummaryContext<'static> {
    SummaryContext {
        marker: "sych:summary:7",
        repo: Some("acme/shop"),
        head_sha: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        base_sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        result_url: None,
        duration_seconds: None,
        earlier: &[],
    }
}

/// `n` open questions of about 120 bytes each, numbered so each one is found exactly.
fn questions(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| format!("Question {i:05}: does the consumer of this event rely on the ordering the outbox gives it today?"))
        .collect()
}

#[test]
fn a_summary_that_fits_is_one_comment_byte_for_byte() {
    let r = result();
    assert_eq!(
        render_summary_parts(&r, &[], &ctx()),
        vec![render_summary(&r, &[], &ctx())]
    );
}

#[test]
fn an_oversized_summary_lists_every_unknown_across_ordered_comments() {
    let mut r = result();
    r.unresolved_questions = questions(2_000);
    let nit = r
        .findings
        .first()
        .cloned()
        .expect("a finding in the fixture");
    r.findings.extend((0..300).map(|i| {
        let mut f = nit.clone();
        f.category = FindingCategory::Nit;
        f.fingerprint = sha256(format!("nit-{i}").as_bytes());
        f.title = format!("Nit {i:03} about naming");
        f
    }));

    let parts = render_summary_parts(&r, &[], &ctx());
    let n = parts.len();
    assert!(n >= 3, "{n} parts");
    assert!(parts[0].starts_with("<!-- sych:summary:7 -->\n"));
    assert!(parts[0].contains("Continued in the next comments"));
    assert!(parts[0].contains("2000 more in the next comments"));
    for (i, part) in parts.iter().enumerate() {
        assert!(
            part.len() <= LIMIT,
            "part {} is {} bytes",
            i + 1,
            part.len()
        );
        assert!(!part.contains("more not shown"), "part {}", i + 1);
        assert_eq!(
            part.matches("<details>").count(),
            part.matches("</details>").count(),
            "part {} leaves a list open",
            i + 1
        );
        if i > 0 {
            let head = format!("<!-- sych:summary:7:{} -->\n", i + 1);
            let start: String = part.chars().take(80).collect();
            assert!(part.starts_with(&head), "part {}: {start}", i + 1);
            assert!(part.contains(&format!("part {}/{n}", i + 1)));
            assert!(part.contains("Head `bbbbbbbbbbbb`"));
        }
    }

    // Every entry once, in order, and nothing from the later comments repeated in the first.
    let all = parts.concat();
    let mut at = 0;
    for q in questions(2_000).iter().chain(
        &(0..300)
            .map(|i| format!("Nit {i:03} about"))
            .collect::<Vec<_>>(),
    ) {
        assert_eq!(all.matches(q.as_str()).count(), 1, "{q}");
        let found = all.find(q.as_str()).expect("listed");
        assert!(found > at, "{q} is out of order");
        at = found;
    }
    assert!(!parts[0].contains("Question 00000"));
    assert!(parts[n - 1].contains("Prompt for all findings for AI agents"));
}

#[test]
fn a_part_the_latest_summary_no_longer_needs_keeps_its_marker() {
    let gone = summary_part_gone("sych:summary:7:3", ReviewLanguage::En);
    assert!(gone.starts_with("<!-- sych:summary:7:3 -->\n"));
    assert!(gone.contains("no longer used"));
}

#[test]
fn problems_too_long_for_one_comment_keep_their_headings_in_the_first() {
    let mut r = result();
    let base = r.findings[0].clone();
    r.findings = (0..200)
        .map(|i| {
            let mut f = base.clone();
            f.fingerprint = sha256(format!("long-{i}").as_bytes());
            f.title = format!("Long defect {i}");
            f.explanation = "x".repeat(500);
            f
        })
        .collect();
    r.unresolved_questions = vec!["Does any consumer rely on event ordering?".into()];

    let parts = render_summary_parts(&r, &[], &ctx());
    assert_eq!(parts.len(), 2);
    assert!(parts[0].len() <= LIMIT, "{} bytes", parts[0].len());
    assert!((0..200).all(|i| parts[0].contains(&format!(": Long defect {i}\n"))));
    assert!(parts[0].contains("1 more in the next comments"));
    assert!(parts[1].contains("Does any consumer rely on event ordering?"));
}

#[test]
fn an_entry_longer_than_half_a_comment_is_kept_whole() {
    let mut r = result();
    let long = format!("Long question {}", "q".repeat(40_000));
    r.unresolved_questions = vec![long.clone(), "Short question".into()];
    r.unresolved_questions.extend(questions(200));
    let parts = render_summary_parts(&r, &[], &ctx());
    assert!(parts.len() >= 2);
    assert!(parts.iter().all(|p| p.len() <= LIMIT));
    assert!(parts[1..].iter().any(|p| p.contains(&long)), "kept whole");
}

#[test]
fn an_entry_longer_than_a_comment_is_cut_to_fit() {
    let mut r = result();
    r.unresolved_questions = vec![format!("Huge question {}", "q".repeat(70_000))];
    r.unresolved_questions.extend(questions(600));
    let parts = render_summary_parts(&r, &[], &ctx());
    assert!(parts.iter().all(|p| p.len() <= LIMIT));
    assert!(
        parts[1..]
            .iter()
            .any(|p| p.contains("Huge question") && p.contains("…\n"))
    );
    assert!(
        questions(600)
            .iter()
            .all(|q| parts.concat().contains(q.as_str()))
    );
}
